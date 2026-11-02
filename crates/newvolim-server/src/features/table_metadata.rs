//! Producer metadata shared by feature discovery and table decoders.

use std::{collections::BTreeMap, fs, path::Path};

use newvolim_protocol::FeatureMetadata;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MeasurementBinding {
    pub(super) version: u32,
    pub(super) objects: String,
    pub(super) identity_column: String,
    /// Dataset-relative level-zero mask array. Its digest binds values to these exact masks.
    pub(super) masks: String,
    pub(super) masks_sha256: String,
    pub(super) columns: BTreeMap<String, FeatureMetadata>,
}

pub(super) fn measurement_binding(group: &Path) -> Result<Option<MeasurementBinding>, String> {
    let path = metadata_path(group);
    if !path.is_file() {
        return Ok(None);
    }
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(path).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    let attributes = json.get("attributes").unwrap_or(&json);
    attributes
        .get("rozt_features")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("invalid feature binding {}: {error}", group.display()))
}

pub(super) fn table_region(group: &Path) -> Option<String> {
    let bytes = fs::read(metadata_path(group)).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let attributes = json.get("attributes").unwrap_or(&json);
    let path = attributes
        .pointer("/region/path")
        .or_else(|| attributes.get("region"))
        .and_then(|value| value.as_str())?;
    Path::new(path)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
}

fn metadata_path(group: &Path) -> std::path::PathBuf {
    if group.join("zarr.json").is_file() {
        group.join("zarr.json")
    } else {
        group.join(".zattrs")
    }
}

/// The length unit a coordinate column name declares by its suffix, or `None` for level-zero
/// voxel indices.
pub(super) fn physical_column_unit(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    [
        "_um",
        "_µm",
        "_μm",
        "_micrometer",
        "_micrometre",
        "_micron",
        "_microns",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
    .then_some("micrometer")
}

/// Metres per one of a declared length unit; `None` for anything that is not a length.
pub(super) fn length_unit_meters(unit: &str) -> Option<f64> {
    Some(match unit.trim().to_lowercase().as_str() {
        "m" | "meter" | "metre" => 1.0,
        "mm" | "millimeter" | "millimetre" => 1e-3,
        "um" | "µm" | "μm" | "micrometer" | "micrometre" | "micron" | "microns" => 1e-6,
        "nm" | "nanometer" | "nanometre" => 1e-9,
        "pm" | "picometer" | "picometre" => 1e-12,
        _ => return None,
    })
}
