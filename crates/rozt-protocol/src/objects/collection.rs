//! Stable contracts for cross-dataset observation collections.

use std::collections::{BTreeMap, HashSet};

use crate::sources::metadata::ImageMetadataProperty;
use crate::sources::version::PinnedDatasetVersion;
use crate::PropertyValueKind;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const COLLECTION_MANIFEST_VERSION: u32 = 2;

macro_rules! string_id {
    ($name:ident) => {
        #[derive(
            Clone, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

string_id!(CollectionId);
string_id!(DatasetId);
string_id!(ObjectTableId);
string_id!(IdentityDomain);
string_id!(EmbeddingId);
string_id!(DisplayRecipeId);

/// Opaque identity assigned by a catalog authority. User-entered names and paths are locators and
/// must never be converted into this type without catalog resolution.
#[derive(
    Clone, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct CanonicalDatasetId(String);

impl CanonicalDatasetId {
    pub fn new(value: String) -> Result<Self, &'static str> {
        let valid = !value.is_empty()
            && value.len() <= 255
            && value != "."
            && value != ".."
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
        valid
            .then_some(Self(value))
            .ok_or("canonical dataset ID is invalid")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CanonicalDatasetId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<CanonicalDatasetId> for String {
    fn from(value: CanonicalDatasetId) -> Self {
        value.0
    }
}

impl std::fmt::Display for CanonicalDatasetId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl AsRef<str> for CanonicalDatasetId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// A user-facing catalog name or other resolver input. It is never cache/publication identity.
pub type DatasetLocatorId = DatasetId;

/// Catalog-qualified identity of the image which owns a collection observation.
///
/// `DatasetId` remains in collection files only as a human-readable legacy locator. New writers
/// must populate this authority at admission so image lookup and caches never depend on a name
/// which can be duplicated or moved between catalog sources.
#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionDatasetAuthority {
    pub source_id: String,
    pub dataset_id: CanonicalDatasetId,
    pub publication: PinnedDatasetVersion,
    pub source_revision: String,
}

impl DatasetId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for DatasetId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl AsRef<str> for DatasetId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectRef {
    /// Present for every newly written collection. `None` is accepted only while reading an old
    /// manifest and must be resolved uniquely against the live catalog before image access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<CollectionDatasetAuthority>,
    pub dataset_id: DatasetId,
    pub table_id: ObjectTableId,
    pub identity_domain: IdentityDomain,
    pub object_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timepoint: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectLocator {
    pub centroid_xyz: [f64; 3],
    pub bounds_min_xyz: [f64; 3],
    pub bounds_max_xyz: [f64; 3],
}

impl ObjectLocator {
    pub fn validate(&self) -> Result<(), String> {
        if self
            .centroid_xyz
            .iter()
            .chain(&self.bounds_min_xyz)
            .chain(&self.bounds_max_xyz)
            .any(|value| !value.is_finite())
        {
            return Err("object locator contains a non-finite coordinate".into());
        }
        if (0..3).any(|axis| self.bounds_min_xyz[axis] > self.bounds_max_xyz[axis]) {
            return Err("object locator has reversed bounds".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CollectionColumnType {
    Boolean,
    UnsignedInteger,
    SignedInteger,
    Float,
    String,
    Categorical,
}

impl From<PropertyValueKind> for CollectionColumnType {
    fn from(value: PropertyValueKind) -> Self {
        match value {
            PropertyValueKind::Boolean => Self::Boolean,
            PropertyValueKind::Integer => Self::SignedInteger,
            PropertyValueKind::Number => Self::Float,
            PropertyValueKind::Text => Self::String,
            PropertyValueKind::Category => Self::Categorical,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CollectionColumnRole {
    Measurement,
    Classification,
    Population,
    EmbeddingCoordinate,
    Feature,
    Locator,
    ImageMetadata,
    Other,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CollectionColumnScope {
    #[default]
    Observation,
    Dataset,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionColumn {
    pub name: String,
    pub data_type: CollectionColumnType,
    pub role: CollectionColumnRole,
    #[serde(default)]
    pub scope: CollectionColumnScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionSource {
    /// Immutable image authority captured when the collection job was admitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<CollectionDatasetAuthority>,
    pub dataset_id: DatasetId,
    pub table_id: ObjectTableId,
    pub identity_domain: IdentityDomain,
    pub revision: String,
    #[serde(default)]
    pub locator_space: LocatorCoordinateSpace,
    /// Registry-resolved URI. It is descriptive and never grants filesystem access by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    pub observation_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_metadata_revision: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub image_metadata: BTreeMap<String, ImageMetadataProperty>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LocatorCoordinateSpace {
    #[default]
    Voxel,
    Physical,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionEmbedding {
    pub id: EmbeddingId,
    pub display_name: String,
    pub coordinate_columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random_seed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<CollectionEmbeddingDiagnostics>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionEmbeddingDiagnostics {
    /// Variance explained by each stored PCA component. For UMAP this may describe only its PCA
    /// preprocessing basis and is labelled accordingly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub explained_variance_ratio: Vec<f64>,
    #[serde(default)]
    pub preprocessing_only: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelDisplayRecipe {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_names: Vec<String>,
    pub color: [u8; 3],
    #[serde(default)]
    pub inverted: bool,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<[f64; 2]>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CropPolicy {
    #[serde(default = "default_bounds_multiplier")]
    pub bounds_multiplier: f64,
    #[serde(default)]
    pub minimum_padding_physical: f64,
}

impl Default for CropPolicy {
    fn default() -> Self {
        Self {
            bounds_multiplier: default_bounds_multiplier(),
            minimum_padding_physical: 0.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageDisplayRecipe {
    pub id: DisplayRecipeId,
    pub display_name: String,
    #[serde(default)]
    pub channels: Vec<ChannelDisplayRecipe>,
    #[serde(default)]
    pub crop: CropPolicy,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetDisplayRecipe {
    pub dataset_id: DatasetId,
    pub recipe_id: DisplayRecipeId,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producing_job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_model_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalization: Option<serde_json::Value>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionManifest {
    pub schema_version: u32,
    pub id: CollectionId,
    pub display_name: String,
    pub observation_count: u64,
    pub sources: Vec<CollectionSource>,
    pub columns: Vec<CollectionColumn>,
    #[serde(default)]
    pub embeddings: Vec<CollectionEmbedding>,
    #[serde(default)]
    pub display_recipes: Vec<ImageDisplayRecipe>,
    #[serde(default)]
    pub dataset_display_recipes: Vec<DatasetDisplayRecipe>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_store: Option<String>,
    pub provenance: CollectionProvenance,
}

impl CollectionManifest {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=COLLECTION_MANIFEST_VERSION).contains(&self.schema_version) {
            return Err(format!(
                "unsupported collection manifest schema {}",
                self.schema_version
            ));
        }
        validate_component("collection ID", &self.id.0)?;
        if self.display_name.trim().is_empty() {
            return Err("collection display name is empty".into());
        }
        if self.sources.is_empty() {
            return Err("collection has no sources".into());
        }
        let mut sources = HashSet::new();
        for source in &self.sources {
            validate_component("dataset ID", &source.dataset_id.0)?;
            validate_component("object table ID", &source.table_id.0)?;
            if source.identity_domain.0.trim().is_empty()
                || source.identity_domain.0.chars().any(char::is_control)
            {
                return Err("invalid identity domain".into());
            }
            if source.revision.trim().is_empty() || source.observation_path.trim().is_empty() {
                return Err("collection source has an empty revision or observation path".into());
            }
            if !sources.insert((
                source.dataset_id.clone(),
                source.table_id.clone(),
                source.identity_domain.clone(),
            )) {
                return Err("collection has a duplicate source".into());
            }
        }
        let mut columns = HashSet::new();
        for column in &self.columns {
            if column.name.trim().is_empty() || !columns.insert(column.name.as_str()) {
                return Err("collection has an empty or duplicate column name".into());
            }
        }
        let mut embeddings = HashSet::new();
        for embedding in &self.embeddings {
            validate_component("embedding ID", &embedding.id.0)?;
            if !embeddings.insert(embedding.id.clone())
                || !(2..=64).contains(&embedding.coordinate_columns.len())
                || embedding
                    .coordinate_columns
                    .iter()
                    .any(|column| !columns.contains(column.as_str()))
            {
                return Err("collection has an invalid embedding".into());
            }
        }
        let recipe_ids = self
            .display_recipes
            .iter()
            .map(|recipe| recipe.id.clone())
            .collect::<HashSet<_>>();
        if recipe_ids.len() != self.display_recipes.len()
            || self.dataset_display_recipes.iter().any(|binding| {
                !recipe_ids.contains(&binding.recipe_id)
                    || !self
                        .sources
                        .iter()
                        .any(|source| source.dataset_id == binding.dataset_id)
            })
        {
            return Err("collection has an invalid display recipe binding".into());
        }
        for recipe in &self.display_recipes {
            if !recipe.crop.bounds_multiplier.is_finite()
                || recipe.crop.bounds_multiplier < 1.0
                || !recipe.crop.minimum_padding_physical.is_finite()
                || recipe.crop.minimum_padding_physical < 0.0
                || recipe.channels.iter().any(|channel| {
                    channel.channel_id.is_none() && channel.channel_name.is_none()
                        || channel.window.is_some_and(|window| {
                            window.iter().any(|value| !value.is_finite()) || window[0] > window[1]
                        })
                })
            {
                return Err("collection has an invalid display recipe".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionSummary {
    pub id: CollectionId,
    pub display_name: String,
    pub observation_count: u64,
    pub source_count: u64,
    pub embedding_count: u64,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObservationLookupRequest {
    pub objects: Vec<ObjectRef>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocatedObject {
    pub object: ObjectRef,
    pub source_revision: String,
    pub locator: ObjectLocator,
    #[serde(default)]
    pub stale: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddingSampleQuery {
    pub embedding_id: EmbeddingId,
    #[serde(default = "default_embedding_sample_limit")]
    pub limit: u32,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddingPoint {
    pub object: ObjectRef,
    pub source_revision: String,
    pub locator: ObjectLocator,
    pub coordinates: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_category: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionCategory {
    pub value: String,
    pub display_name: String,
    pub color_srgb: [u8; 3],
    pub count: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum CollectionColorEncoding {
    Numeric { minimum: f64, maximum: f64 },
    Categorical { categories: Vec<CollectionCategory> },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbeddingSample {
    pub embedding_id: EmbeddingId,
    /// Coordinates present in each point, in order. Queries return only the selected 2D or 3D
    /// projection even when the stored reduction contains many components.
    pub coordinate_columns: Vec<String>,
    pub total_count: u64,
    pub points: Vec<EmbeddingPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_encoding: Option<CollectionColorEncoding>,
}

/// One numeric clause in a collection query. Clauses are combined with logical AND. Keeping the
/// predicate typed here prevents the browser and server from inventing incompatible JSON shapes.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionRangePredicate {
    pub column: String,
    pub minimum: f64,
    pub maximum: f64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionHistogramRequest {
    pub column: String,
    #[serde(default = "default_histogram_bins")]
    pub bins: u16,
    #[serde(default)]
    pub predicates: Vec<CollectionRangePredicate>,
    /// Optional categorical dataset column used to split the histogram. Every group uses the
    /// same numeric range and bins, so clients can compare them directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionHistogramGroup {
    pub value: String,
    pub display_name: String,
    pub color_srgb: [u8; 3],
    pub counts: Vec<u64>,
    pub matching_count: u64,
    pub missing_count: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionHistogram {
    pub column: String,
    pub range: [f64; 2],
    pub counts: Vec<u64>,
    pub matching_count: u64,
    pub missing_count: u64,
    pub total_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<CollectionHistogramGroup>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionEmbeddingQuery {
    pub embedding_id: EmbeddingId,
    #[serde(default = "default_embedding_sample_limit")]
    pub limit: u32,
    #[serde(default)]
    pub predicates: Vec<CollectionRangePredicate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_column: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub axes: Vec<String>,
}

/// Typed payload for the compiled `analysis.build-collection` Blockflow job. Paths are resolved
/// by ROZT; the browser supplies registry and table identities only.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildCollectionJobPayload {
    pub collection_id: CollectionId,
    pub display_name: String,
    pub sources: Vec<CollectionJobSource>,
    #[serde(default)]
    pub measurement_columns: Vec<String>,
    pub embedding: CollectionJobEmbedding,
    #[serde(default)]
    pub display_recipes: Vec<ImageDisplayRecipe>,
    #[serde(default)]
    pub dataset_display_recipes: Vec<DatasetDisplayRecipe>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionJobSource {
    pub dataset_id: DatasetId,
    pub table_id: ObjectTableId,
    pub identity_domain: IdentityDomain,
    #[serde(default = "default_identity_column")]
    pub identity_column: String,
    #[serde(default = "default_centroid_x")]
    pub x_column: String,
    #[serde(default = "default_centroid_y")]
    pub y_column: String,
    #[serde(default = "default_centroid_z")]
    pub z_column: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timepoint_column: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds_columns: Option<BoundsColumnNames>,
    /// Optional per-object radius, expressed in the same coordinate space as the locator.
    /// Explicit bounds take precedence; `fallback_radius` is used when this is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_column: Option<String>,
    #[serde(default = "default_object_radius")]
    pub fallback_radius: f64,
    #[serde(default)]
    pub locator_space: LocatorCoordinateSpace,
    /// Server-hydrated source revision. Clients cannot use it to select a filesystem resource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_revision: Option<String>,
    /// Server-hydrated immutable image authority. Browser payloads cannot select it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub resolved_authority: Option<CollectionDatasetAuthority>,
    /// Server-hydrated image metadata snapshot. Clients cannot select its contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub resolved_image_metadata_revision: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(skip)]
    pub resolved_image_metadata: BTreeMap<String, ImageMetadataProperty>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoundsColumnNames {
    pub min_x: String,
    pub min_y: String,
    pub min_z: String,
    pub max_x: String,
    pub max_y: String,
    pub max_z: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CollectionJobEmbedding {
    pub id: EmbeddingId,
    pub display_name: String,
    pub x_column: String,
    pub y_column: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_column: Option<String>,
    /// Further stored reduction components. They can later be selected as display axes without
    /// recomputing the reduction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random_seed: Option<u64>,
    #[serde(default)]
    pub computation: CollectionEmbeddingComputation,
}

/// How coordinates for an analysis collection are obtained. Existing columns
/// remain useful for interoperability; computed variants make preprocessing
/// and algorithm parameters part of the typed durable job contract.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CollectionEmbeddingComputation {
    #[default]
    ExistingColumns,
    Pca {
        feature_columns: Vec<String>,
    },
    Umap {
        feature_columns: Vec<String>,
        #[serde(default = "default_umap_neighbors")]
        n_neighbors: u32,
        #[serde(default = "default_umap_min_dist")]
        min_dist: f32,
        #[serde(default = "default_umap_spread")]
        spread: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epochs: Option<u32>,
        #[serde(default = "default_umap_pca_dimensions")]
        pca_dimensions: u32,
        #[serde(default = "default_embedding_seed")]
        initialization_seed: u64,
    },
}

impl CollectionEmbeddingComputation {
    pub fn feature_columns(&self) -> &[String] {
        match self {
            Self::ExistingColumns => &[],
            Self::Pca { feature_columns }
            | Self::Umap {
                feature_columns, ..
            } => feature_columns,
        }
    }
}

const fn default_umap_neighbors() -> u32 {
    15
}

const fn default_umap_min_dist() -> f32 {
    0.1
}

const fn default_umap_spread() -> f32 {
    1.0
}

const fn default_umap_pca_dimensions() -> u32 {
    50
}

const fn default_embedding_seed() -> u64 {
    42
}

const fn default_true() -> bool {
    true
}

const fn default_bounds_multiplier() -> f64 {
    1.5
}

const fn default_embedding_sample_limit() -> u32 {
    50_000
}

const fn default_histogram_bins() -> u16 {
    64
}

fn default_identity_column() -> String {
    "label_id".into()
}

fn default_centroid_x() -> String {
    "centroid_x".into()
}

fn default_centroid_y() -> String {
    "centroid_y".into()
}

fn default_centroid_z() -> String {
    "centroid_z".into()
}

const fn default_object_radius() -> f64 {
    4.0
}

fn validate_component(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return Err(format!("invalid {label}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_ref_json_uses_one_strict_camel_case_contract() {
        let value = serde_json::json!({
            "datasetId": "image-a",
            "tableId": "cells",
            "identityDomain": "label/cells",
            "objectId": 42,
            "timepoint": 3
        });
        let object: ObjectRef = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(object).unwrap(), value);
        assert!(serde_json::from_value::<ObjectRef>(serde_json::json!({
            "dataset_id": "image-a",
            "tableId": "cells",
            "identityDomain": "label/cells",
            "objectId": 42
        }))
        .is_err());
    }

    #[test]
    fn legacy_collection_column_and_image_property_fixture_is_stable() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/property_compat/object-collection-v1.json"
        )))
        .unwrap();
        let manifest: CollectionManifest = serde_json::from_value(fixture.clone()).unwrap();
        manifest.validate().unwrap();
        assert_eq!(serde_json::to_value(manifest).unwrap(), fixture);
    }

    #[test]
    fn embedding_computation_json_is_typed_and_strict() {
        let value = serde_json::json!({
            "kind": "umap",
            "featureColumns": ["area", "mean_dapi"],
            "nNeighbors": 20,
            "minDist": 0.05,
            "spread": 1.0,
            "pcaDimensions": 2,
            "initializationSeed": 7
        });
        let computation: CollectionEmbeddingComputation =
            serde_json::from_value(value.clone()).unwrap();
        let encoded = serde_json::to_value(&computation).unwrap();
        assert_eq!(encoded["kind"], "umap");
        assert_eq!(encoded["featureColumns"], value["featureColumns"]);
        assert!(encoded.get("feature_columns").is_none());
        assert_eq!(
            serde_json::from_value::<CollectionEmbeddingComputation>(encoded).unwrap(),
            computation
        );
        assert!(
            serde_json::from_value::<CollectionEmbeddingComputation>(serde_json::json!({
                "kind": "umap",
                "feature_columns": ["area", "mean_dapi"]
            }))
            .is_err()
        );
    }
}
