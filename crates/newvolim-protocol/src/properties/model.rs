use std::{collections::BTreeMap, fmt};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{DatasetId, PinnedDatasetVersion};

const MAX_PROPERTY_KEY_BYTES: usize = 128;
const MAX_PROPERTY_SOURCE_ID_BYTES: usize = 256;

/// A canonical namespaced property key such as `user:phenotype` or `rozt:trace-method`.
///
/// New writes use this strict form. Domain-specific compatibility readers remain responsible for
/// accepting legacy keys which predate the shared property contract.
#[derive(
    Clone, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct PropertyKey(String);

impl PropertyKey {
    pub fn new(value: impl Into<String>) -> Result<Self, &'static str> {
        let value = value.into();
        let Some((namespace, name)) = value.split_once(':') else {
            return Err("property key must contain a namespace separated by ':'");
        };
        if value.len() > MAX_PROPERTY_KEY_BYTES
            || !valid_key_part(namespace)
            || !valid_key_part(name)
            || name.contains(':')
        {
            return Err("property key must be a lowercase namespaced ASCII identifier");
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn valid_key_part(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        })
}

impl TryFrom<String> for PropertyKey {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PropertyKey> for String {
    fn from(value: PropertyKey) -> Self {
        value.0
    }
}

impl fmt::Display for PropertyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl AsRef<str> for PropertyKey {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// A source-local property authority, for example a tracking or annotation-layer document.
#[derive(
    Clone, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct PropertySourceId(String);

impl PropertySourceId {
    pub fn new(value: impl Into<String>) -> Result<Self, &'static str> {
        let value = value.into();
        if value.is_empty()
            || value.len() > MAX_PROPERTY_SOURCE_ID_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(
                "property source ID must be nonempty, bounded and contain no control characters",
            );
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PropertySourceId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PropertySourceId> for String {
    fn from(value: PropertySourceId) -> Self {
        value.0
    }
}

impl fmt::Display for PropertySourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// A finite floating-point property value, valid by construction and deserialization.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct FinitePropertyNumber(f64);

impl FinitePropertyNumber {
    pub fn new(value: f64) -> Result<Self, &'static str> {
        value
            .is_finite()
            .then_some(Self(value))
            .ok_or("property number must be finite")
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for FinitePropertyNumber {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<FinitePropertyNumber> for f64 {
    fn from(value: FinitePropertyNumber) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PropertyValueKind {
    Boolean,
    Integer,
    Number,
    Text,
    Category,
}

/// The scalar value shared by authored assertions and measured columns.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum PropertyValue {
    Boolean(bool),
    Integer(i64),
    Number(FinitePropertyNumber),
    Text(String),
    Category(String),
}

impl PropertyValue {
    pub const fn kind(&self) -> PropertyValueKind {
        match self {
            Self::Boolean(_) => PropertyValueKind::Boolean,
            Self::Integer(_) => PropertyValueKind::Integer,
            Self::Number(_) => PropertyValueKind::Number,
            Self::Text(_) => PropertyValueKind::Text,
            Self::Category(_) => PropertyValueKind::Category,
        }
    }
}

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "camelCase")]
pub enum PropertySubjectKind {
    Image,
    Annotation,
    Detection,
    Track,
    Lineage,
    Division,
    TrackingLink,
    TraceGraph,
    GraphNode,
    GraphEdge,
}

/// Stable domain identity within a [`PropertyScope`].
#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PropertySubject {
    Image,
    Annotation { annotation_id: String },
    Detection { detection_id: u64 },
    Track { track_id: u64 },
    Lineage { lineage_id: u64 },
    Division { parent_track_id: u64 },
    TrackingLink { link_id: u64 },
    TraceGraph { graph_id: String },
    GraphNode { graph_id: String, node_id: String },
    GraphEdge { graph_id: String, edge_id: String },
}

impl PropertySubject {
    pub const fn kind(&self) -> PropertySubjectKind {
        match self {
            Self::Image => PropertySubjectKind::Image,
            Self::Annotation { .. } => PropertySubjectKind::Annotation,
            Self::Detection { .. } => PropertySubjectKind::Detection,
            Self::Track { .. } => PropertySubjectKind::Track,
            Self::Lineage { .. } => PropertySubjectKind::Lineage,
            Self::Division { .. } => PropertySubjectKind::Division,
            Self::TrackingLink { .. } => PropertySubjectKind::TrackingLink,
            Self::TraceGraph { .. } => PropertySubjectKind::TraceGraph,
            Self::GraphNode { .. } => PropertySubjectKind::GraphNode,
            Self::GraphEdge { .. } => PropertySubjectKind::GraphEdge,
        }
    }
}

/// Dataset and source authority shared by a batch of local property subjects.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyScope {
    pub dataset_id: DatasetId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<PinnedDatasetVersion>,
    pub source_id: PropertySourceId,
    pub source_revision: String,
}

impl PropertyScope {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.dataset_id.as_str().is_empty() || self.dataset_id.as_str().len() > 255 {
            return Err("property scope dataset ID is invalid");
        }
        if self.source_revision.is_empty()
            || self.source_revision.len() > 256
            || self.source_revision.chars().any(char::is_control)
        {
            return Err("property scope source revision is invalid");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "source",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PropertyProvenanceSource {
    User {
        actor: String,
    },
    Import {
        format: String,
    },
    Model {
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
    Job {
        job_id: String,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyProvenance {
    pub source: PropertyProvenanceSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<FinitePropertyNumber>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyDefinition {
    pub key: PropertyKey,
    pub value_kind: PropertyValueKind,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default)]
    pub gateable: bool,
    #[serde(default)]
    pub indexed: bool,
    #[serde(default)]
    pub colorable: bool,
    pub allowed_subjects: Vec<PropertySubjectKind>,
}

impl PropertyDefinition {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.display_name.trim().is_empty() || self.allowed_subjects.is_empty() {
            return Err("property definition needs a display name and allowed subjects");
        }
        if self.value_kind == PropertyValueKind::Category && self.categories.is_empty() {
            return Err("category property definition needs a category dictionary");
        }
        if self.value_kind != PropertyValueKind::Category && !self.categories.is_empty() {
            return Err("only category property definitions may declare categories");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyAssignment {
    pub key: PropertyKey,
    pub value: PropertyValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<PropertyProvenance>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PropertyPatchOperation {
    Set { assignment: PropertyAssignment },
    Remove { key: PropertyKey },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyPatch {
    pub scope: PropertyScope,
    pub subject: PropertySubject,
    pub operations: Vec<PropertyPatchOperation>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "operator",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PropertyPredicate {
    Exists {
        key: PropertyKey,
    },
    Equal {
        key: PropertyKey,
        value: PropertyValue,
    },
    NotEqual {
        key: PropertyKey,
        value: PropertyValue,
    },
    CategoryIn {
        key: PropertyKey,
        values: Vec<String>,
    },
    NumberRange {
        key: PropertyKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimum: Option<FinitePropertyNumber>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maximum: Option<FinitePropertyNumber>,
    },
    All {
        predicates: Vec<PropertyPredicate>,
    },
    Any {
        predicates: Vec<PropertyPredicate>,
    },
    Not {
        predicate: Box<PropertyPredicate>,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyReadRequest {
    pub scope: PropertyScope,
    pub subjects: Vec<PropertySubject>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<PropertyKey>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyQueryRequest {
    pub scope: PropertyScope,
    pub subject_kind: PropertySubjectKind,
    pub predicate: PropertyPredicate,
    pub limit: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyRow {
    pub subject: PropertySubject,
    pub values: BTreeMap<PropertyKey, PropertyValue>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertySelection {
    pub scope: PropertyScope,
    pub subjects: Vec<PropertySubject>,
    pub total: u64,
    pub truncated: bool,
}
