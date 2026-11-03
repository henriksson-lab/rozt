//! Canonical browser/server catalog contracts.

use serde::{Deserialize, Serialize};

use crate::jobs::launch::DatasetKind;
use crate::objects::collection::CanonicalDatasetId;
use crate::sources::metadata::{DatasetCatalogMetadata, ImageMetadataKeySummary};
use crate::sources::version::PinnedDatasetVersion;

pub fn default_catalog_source_id() -> String {
    "datasets".to_owned()
}

/// Browser-safe directory paths beneath one configured catalog source. Components are used
/// instead of slash-delimited strings so server and browser cannot disagree about escaping.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogDirectoryList {
    pub source_id: String,
    pub directories: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogCreateDirectoryRequest {
    pub source_id: String,
    #[serde(default)]
    pub parent: Vec<String>,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogMoveDatasetsRequest {
    pub source_id: String,
    pub datasets: Vec<String>,
    #[serde(default)]
    pub destination: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogScanMode {
    #[default]
    Incremental,
    FullAudit,
    Publication,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogScanStatus {
    #[serde(default)]
    pub catalog_revision: u64,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub mode: CatalogScanMode,
    #[serde(default = "idle_phase")]
    pub phase: String,
    #[serde(default)]
    pub started_at_ms: Option<u64>,
    #[serde(default)]
    pub completed_at_ms: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub datasets: u64,
    #[serde(default)]
    pub metadata_reused: u64,
    #[serde(default)]
    pub metadata_loaded: u64,
    /// Incremental signatures cover only configured-root children. This is true only after a
    /// recursive full audit and becomes false after an ordinary incremental scan.
    #[serde(default)]
    pub authoritative: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_full_audit_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_full_audit_due_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn idle_phase() -> String {
    "idle".into()
}

impl Default for CatalogScanStatus {
    fn default() -> Self {
        Self {
            catalog_revision: 0,
            running: false,
            mode: CatalogScanMode::Incremental,
            phase: idle_phase(),
            started_at_ms: None,
            completed_at_ms: None,
            elapsed_ms: None,
            datasets: 0,
            metadata_reused: 0,
            metadata_loaded: 0,
            authoritative: false,
            last_full_audit_ms: None,
            next_full_audit_due_ms: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSource {
    pub id: String,
    pub display_name: String,
    pub kind: CatalogSourceKind,
    pub capabilities: CatalogSourceCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogSourceKind {
    Local,
    S3,
    RemoteCatalog,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSourceCapabilities {
    pub refresh: bool,
    pub write_metadata: bool,
    #[serde(default)]
    pub organize: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetListEntry {
    pub dataset_id: CanonicalDatasetId,
    pub name: String,
    #[serde(default = "default_catalog_source_id")]
    pub source_id: String,
    pub path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absolute_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_of: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<DatasetCatalogMetadata>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetLocator {
    pub source_id: String,
    pub logical_path: Vec<String>,
}

/// Canonical catalog identity. `id` is opaque and stable; names and logical paths are presentation
/// and legacy-routing attributes and may change without changing the identity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetRecord {
    pub id: CanonicalDatasetId,
    pub source_id: String,
    pub logical_path: Vec<String>,
    pub image_locator: DatasetLocator,
    pub feature_locator: DatasetLocator,
    pub kind: DatasetKind,
    pub publication_version: PinnedDatasetVersion,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_names: Vec<String>,
}

impl DatasetRecord {
    /// Exact immutable pixel-source revision used by descriptors and chunk identities.
    pub fn source_revision(&self) -> String {
        format!(
            "dataset-v{};{}",
            self.publication_version.get(),
            self.fingerprint
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasetList {
    /// True when this response contains only the identity needed to open a direct dataset URL.
    /// Consumers which need browsing or cross-dataset choices must hydrate the full catalog once.
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial: bool,
    #[serde(default)]
    pub records: Vec<DatasetRecord>,
    /// Decode-only adapter for catalog responses written before canonical records. It is never
    /// serialized and therefore cannot become a second catalog authority.
    #[serde(default, rename = "datasets", skip_serializing)]
    pub legacy_datasets: Vec<String>,
    #[serde(default)]
    pub sources: Vec<CatalogSource>,
    #[serde(default)]
    pub entries: Vec<DatasetListEntry>,
    #[serde(default)]
    pub metadata_keys: Vec<ImageMetadataKeySummary>,
    #[serde(default)]
    pub plates: Vec<PlateListEntry>,
    #[serde(default)]
    pub catalog_revision: u64,
    #[serde(default)]
    pub scan: CatalogScanStatus,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A cheap plate row: no well arrays or per-field metadata are opened for this response.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlateListEntry {
    pub id: String,
    #[serde(default = "default_catalog_source_id")]
    pub source_id: String,
    pub name: String,
    pub path: Vec<String>,
    pub row_count: u64,
    pub column_count: u64,
    pub well_count: u64,
    pub maximum_field_count: Option<u64>,
    pub acquisition_count: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_json_requires_canonical_dataset_identity() {
        assert!(serde_json::from_value::<DatasetList>(serde_json::json!({
            "entries": [{"name": "cells", "path": ["cells.ome.zarr"]}],
            "catalogRevision": 7
        }))
        .is_err());
        let decoded: DatasetList = serde_json::from_value(serde_json::json!({
            "entries": [{"datasetId":"ds_cells","name": "cells", "path": ["cells.ome.zarr"]}],
            "catalogRevision": 7
        }))
        .unwrap();
        assert_eq!(decoded.entries[0].source_id, "datasets");
        assert_eq!(decoded.entries[0].dataset_id.as_str(), "ds_cells");
        assert!(decoded.records.is_empty());
        assert_eq!(decoded.catalog_revision, 7);
        assert_eq!(decoded.scan.phase, "idle");
        let encoded = serde_json::to_value(decoded).unwrap();
        assert_eq!(encoded["catalogRevision"], 7);
        assert_eq!(encoded["entries"][0]["sourceId"], "datasets");
        assert!(encoded.get("datasets").is_none());
        assert!(encoded.get("catalog_revision").is_none());
    }
}
