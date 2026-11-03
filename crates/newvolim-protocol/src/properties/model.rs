use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::objects::collection::DatasetId;
use crate::sources::version::PinnedDatasetVersion;

const MAX_PROPERTY_KEY_BYTES: usize = 128;
const MAX_PROPERTY_SOURCE_ID_BYTES: usize = 256;
pub(super) const MAX_PROPERTY_TEXT_BYTES: usize = 16 * 1024;
pub(super) const MAX_PROPERTY_OPERATIONS: usize = 256;
const MAX_PROPERTY_PREDICATE_DEPTH: usize = 32;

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

    /// Reversibly project an unrestricted legacy UTF-8 key into a reserved canonical namespace.
    pub fn encode_legacy(namespace: &str, stored: &str) -> Result<Self, String> {
        let mut encoded = String::with_capacity(stored.len().saturating_mul(2).saturating_add(1));
        encoded.push('k');
        for byte in stored.as_bytes() {
            use std::fmt::Write as _;
            write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
        }
        Self::new(format!("{namespace}:{encoded}")).map_err(str::to_owned)
    }

    /// Decode a key produced by [`PropertyKey::encode_legacy`]. `None` means another namespace.
    pub fn decode_legacy(&self, namespace: &str) -> Option<Result<String, String>> {
        let (actual, encoded) = self.as_str().split_once(':')?;
        if actual != namespace {
            return None;
        }
        let encoded = encoded.strip_prefix('k')?;
        if encoded.len() % 2 != 0 {
            return Some(Err("encoded legacy property key has odd length".into()));
        }
        let bytes = (0..encoded.len())
            .step_by(2)
            .map(|offset| u8::from_str_radix(&encoded[offset..offset + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "encoded legacy property key is not hexadecimal".to_owned());
        Some(bytes.and_then(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| "encoded legacy property key is not UTF-8".to_owned())
        }))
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

    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Text(value) if value.len() > MAX_PROPERTY_TEXT_BYTES => {
                Err("property text exceeds the size limit")
            }
            Self::Category(value)
                if value.trim().is_empty()
                    || value.len() > MAX_PROPERTY_SOURCE_ID_BYTES
                    || value.chars().any(char::is_control) =>
            {
                Err("property category is invalid")
            }
            _ => Ok(()),
        }
    }

    /// Stable plain-text projection used by compatibility adapters and compact table cells.
    ///
    /// This is deliberately separate from serde: persisted property values remain tagged JSON,
    /// while legacy metadata/search APIs continue to exchange an untagged scalar string.
    pub fn display_text(&self) -> String {
        match self {
            Self::Boolean(value) => value.to_string(),
            Self::Integer(value) => value.to_string(),
            Self::Number(value) => value.get().to_string(),
            Self::Text(value) | Self::Category(value) => value.clone(),
        }
    }

    /// Compare a legacy text query using this value's canonical scalar type.
    pub fn matches_text(&self, candidate: &str) -> bool {
        match self {
            Self::Boolean(value) => candidate.parse::<bool>().is_ok_and(|item| item == *value),
            Self::Integer(value) => candidate.parse::<i64>().is_ok_and(|item| item == *value),
            Self::Number(value) => candidate
                .parse::<f64>()
                .is_ok_and(|item| item == value.get()),
            Self::Text(value) | Self::Category(value) => candidate == value,
        }
    }

    /// Legacy categorical projection. Numeric values intentionally stay numeric columns.
    pub fn category_text(&self) -> Option<String> {
        match self {
            Self::Text(value) | Self::Category(value) => Some(value.clone()),
            Self::Boolean(value) => Some(value.to_string()),
            Self::Integer(_) | Self::Number(_) => None,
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

    pub fn validate(&self) -> Result<(), &'static str> {
        let valid = match self {
            Self::Image
            | Self::Detection { .. }
            | Self::Track { .. }
            | Self::Lineage { .. }
            | Self::Division { .. }
            | Self::TrackingLink { .. } => true,
            Self::Annotation { annotation_id } => valid_identity(annotation_id),
            Self::TraceGraph { graph_id } => valid_identity(graph_id),
            Self::GraphNode { graph_id, node_id } => {
                valid_identity(graph_id) && valid_identity(node_id)
            }
            Self::GraphEdge { graph_id, edge_id } => {
                valid_identity(graph_id) && valid_identity(edge_id)
            }
        };
        valid
            .then_some(())
            .ok_or("property subject identity is invalid")
    }
}

fn valid_identity(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAX_PROPERTY_SOURCE_ID_BYTES
        && !value.chars().any(char::is_control)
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
        let dataset_id: &str = self.dataset_id.as_ref();
        if dataset_id.is_empty() || dataset_id.len() > 255 {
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

impl PropertyProvenance {
    pub fn validate(&self) -> Result<(), &'static str> {
        let source_valid = match &self.source {
            PropertyProvenanceSource::User { actor } => valid_identity(actor),
            PropertyProvenanceSource::Import { format } => valid_identity(format),
            PropertyProvenanceSource::Model { model, revision } => {
                valid_identity(model) && revision.as_deref().map(valid_identity).unwrap_or(true)
            }
            PropertyProvenanceSource::Job { job_id } => valid_identity(job_id),
        };
        if !source_valid
            || self
                .recorded_at
                .as_deref()
                .is_some_and(|value| !valid_identity(value))
            || self
                .method
                .as_deref()
                .is_some_and(|value| !valid_identity(value))
        {
            return Err("property provenance identity is invalid");
        }
        if self
            .confidence
            .is_some_and(|value| !(0.0..=1.0).contains(&value.get()))
        {
            return Err("property provenance confidence must be between zero and one");
        }
        Ok(())
    }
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
        if self.allowed_subjects.iter().collect::<BTreeSet<_>>().len()
            != self.allowed_subjects.len()
            || self.categories.iter().collect::<BTreeSet<_>>().len() != self.categories.len()
            || self.categories.iter().any(|value| {
                value.trim().is_empty()
                    || value.len() > MAX_PROPERTY_SOURCE_ID_BYTES
                    || value.chars().any(char::is_control)
            })
        {
            return Err("property definition contains duplicate or invalid entries");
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

/// One value in a small inline property bag. The key lives only in the surrounding map, so a
/// persisted bag cannot encode contradictory map/assignment identities.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyBagEntry {
    pub value: PropertyValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<PropertyProvenance>,
}

impl PropertyBagEntry {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.value.validate()?;
        if let Some(provenance) = &self.provenance {
            provenance.validate()?;
        }
        Ok(())
    }
}

impl From<PropertyAssignment> for (PropertyKey, PropertyBagEntry) {
    fn from(assignment: PropertyAssignment) -> Self {
        (
            assignment.key,
            PropertyBagEntry {
                value: assignment.value,
                provenance: assignment.provenance,
            },
        )
    }
}

/// Validated, concrete helper for low-cardinality authored properties. High-cardinality measured
/// data remains columnar and must not be materialized into this representation.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    try_from = "BTreeMap<PropertyKey, PropertyBagEntry>",
    into = "BTreeMap<PropertyKey, PropertyBagEntry>"
)]
pub struct PropertyBag(BTreeMap<PropertyKey, PropertyBagEntry>);

impl TryFrom<BTreeMap<PropertyKey, PropertyBagEntry>> for PropertyBag {
    type Error = &'static str;

    fn try_from(entries: BTreeMap<PropertyKey, PropertyBagEntry>) -> Result<Self, Self::Error> {
        let bag = Self(entries);
        bag.validate()?;
        Ok(bag)
    }
}

impl From<PropertyBag> for BTreeMap<PropertyKey, PropertyBagEntry> {
    fn from(bag: PropertyBag) -> Self {
        bag.0
    }
}

impl PropertyBag {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&PropertyKey, &PropertyBagEntry)> {
        self.0.iter()
    }

    pub fn get(&self, key: &PropertyKey) -> Option<&PropertyBagEntry> {
        self.0.get(key)
    }

    pub fn insert(
        &mut self,
        key: PropertyKey,
        entry: PropertyBagEntry,
    ) -> Result<Option<PropertyBagEntry>, &'static str> {
        entry.validate()?;
        if self.0.len() >= MAX_PROPERTY_OPERATIONS && !self.0.contains_key(&key) {
            return Err("property bag exceeds the entry limit");
        }
        Ok(self.0.insert(key, entry))
    }

    pub fn remove(&mut self, key: &PropertyKey) -> Option<PropertyBagEntry> {
        self.0.remove(key)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.0.len() > MAX_PROPERTY_OPERATIONS {
            return Err("property bag exceeds the entry limit");
        }
        for entry in self.0.values() {
            entry.validate()?;
        }
        Ok(())
    }
}

impl PropertyAssignment {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.value.validate()?;
        if let Some(provenance) = &self.provenance {
            provenance.validate()?;
        }
        Ok(())
    }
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

impl PropertyPatch {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.scope.validate()?;
        self.subject.validate()?;
        if self.operations.is_empty() || self.operations.len() > MAX_PROPERTY_OPERATIONS {
            return Err("property patch operation count is invalid");
        }
        let mut keys = BTreeSet::new();
        for operation in &self.operations {
            let key = match operation {
                PropertyPatchOperation::Set { assignment } => {
                    assignment.validate()?;
                    &assignment.key
                }
                PropertyPatchOperation::Remove { key } => key,
            };
            if !keys.insert(key) {
                return Err("property patch changes a key more than once");
            }
        }
        Ok(())
    }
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

impl PropertyPredicate {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.validate_at_depth(0)
    }

    fn validate_at_depth(&self, depth: usize) -> Result<(), &'static str> {
        if depth >= MAX_PROPERTY_PREDICATE_DEPTH {
            return Err("property predicate is too deeply nested");
        }
        match self {
            Self::Exists { .. } => Ok(()),
            Self::Equal { value, .. } | Self::NotEqual { value, .. } => value.validate(),
            Self::CategoryIn { values, .. } => {
                if values.is_empty()
                    || values.len() > MAX_PROPERTY_OPERATIONS
                    || values.iter().collect::<BTreeSet<_>>().len() != values.len()
                    || values.iter().any(|value| {
                        value.trim().is_empty()
                            || value.len() > MAX_PROPERTY_SOURCE_ID_BYTES
                            || value.chars().any(char::is_control)
                    })
                {
                    Err("property category predicate values are invalid")
                } else {
                    Ok(())
                }
            }
            Self::NumberRange {
                minimum, maximum, ..
            } => {
                if minimum.is_none() && maximum.is_none() {
                    return Err("property numeric range needs at least one bound");
                }
                if minimum.zip(*maximum).is_some_and(|(a, b)| a > b) {
                    return Err("property numeric range is reversed");
                }
                Ok(())
            }
            Self::All { predicates } | Self::Any { predicates } => {
                if predicates.is_empty() || predicates.len() > MAX_PROPERTY_OPERATIONS {
                    return Err("property predicate group size is invalid");
                }
                for predicate in predicates {
                    predicate.validate_at_depth(depth + 1)?;
                }
                Ok(())
            }
            Self::Not { predicate } => predicate.validate_at_depth(depth + 1),
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyReadRequest {
    pub scope: PropertyScope,
    pub subjects: Vec<PropertySubject>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<PropertyKey>,
}

impl PropertyReadRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.scope.validate()?;
        if self.subjects.is_empty() || self.subjects.len() > 100_000 {
            return Err("property read subject count is invalid");
        }
        if self.keys.len() > MAX_PROPERTY_OPERATIONS
            || self.keys.iter().collect::<BTreeSet<_>>().len() != self.keys.len()
        {
            return Err("property read keys are duplicated or exceed the limit");
        }
        for subject in &self.subjects {
            subject.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PropertyQueryRequest {
    pub scope: PropertyScope,
    pub subject_kind: PropertySubjectKind,
    pub predicate: PropertyPredicate,
    pub limit: u64,
}

impl PropertyQueryRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.scope.validate()?;
        self.predicate.validate()?;
        if self.limit == 0 || self.limit > 1_000_000 {
            return Err("property query limit is invalid");
        }
        Ok(())
    }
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
