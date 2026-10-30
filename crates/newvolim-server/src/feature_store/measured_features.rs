//! Optional, producer-neutral measurements attached to an existing detection population.
//! Values are joined once at discovery, so every existing numeric-column consumer (including
//! gates and population series) sees the same values. Never join on track ID or row position.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FeatureMetadata {
    pub label: String,
    pub unit: String,
    pub source: String,
    pub statistic: String,
    pub producer: String,
}

#[derive(Serialize)]
pub struct FeatureSeries {
    pub column: String,
    pub lines: Vec<crate::tracking::TrackSeries>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Binding {
    version: u32,
    objects: String,
    identity_column: String,
    /// Dataset-relative level-zero mask array. Its digest binds values to these exact masks.
    masks: String,
    masks_sha256: String,
    columns: BTreeMap<String, FeatureMetadata>,
}

pub(super) fn binding(group: &Path) -> Result<Option<Binding>, String> {
    let path = if group.join("zarr.json").is_file() {
        group.join("zarr.json")
    } else {
        group.join(".zattrs")
    };
    if !path.is_file() {
        return Ok(None);
    }
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let attrs = json.get("attributes").unwrap_or(&json);
    attrs
        .get("rozt_features")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| format!("invalid feature binding {}: {e}", group.display()))
}

/// SHA256 over sorted relative UTF-8 paths and file contents. Each path and content is prefixed
/// with its byte length as little-endian u64. Array metadata and absent/present chunks are bound.
/// This runs once per mask array per dataset discovery, never per plot or timepoint request.
pub(super) fn mask_digest(array: &Path) -> Result<String, String> {
    fn files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_type().map_err(|e| e.to_string())?.is_symlink() {
                return Err("mask revision hashing does not follow symbolic links".into());
            }
            if entry.path().is_dir() {
                files(root, &entry.path(), out)?;
            } else {
                out.push(
                    entry
                        .path()
                        .strip_prefix(root)
                        .map_err(|e| e.to_string())?
                        .to_owned(),
                );
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    files(array, array, &mut paths)?;
    paths.sort();
    let mut hash = Sha256::new();
    for path in paths {
        let text = path.to_str().ok_or("non-UTF8 mask path")?;
        let bytes = fs::read(array.join(&path)).map_err(|e| e.to_string())?;
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn attach(root: &Path, data: &mut DatasetFeatures) -> Result<(), String> {
    let mut digests = HashMap::new();
    for features in &data.tables {
        let Some(binding) = binding(&root.join("tables").join(&features.name))? else {
            continue;
        };
        if binding.version != 1 {
            return Err("unsupported rozt_features version".into());
        }
        if !matches!(
            Path::new(&binding.objects)
                .components()
                .collect::<Vec<_>>()
                .as_slice(),
            [std::path::Component::Normal(_)]
        ) {
            return Err("feature objects must name one dataset-local table".into());
        }
        let array = root
            .join(&binding.masks)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let label_root = root
            .join("labels")
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !array.starts_with(&label_root) {
            return Err("feature masks must be dataset-local labels".into());
        }
        let digest = match digests.get(&array) {
            Some(value) => value,
            None => {
                let value = mask_digest(&array)?;
                digests.entry(array.clone()).or_insert(value)
            }
        };
        if digest != &binding.masks_sha256 {
            return Err(format!(
                "stale measurements {}: mask revision differs",
                features.name
            ));
        }
        let table = data
            .objects
            .iter_mut()
            .find(|table| table.name == binding.objects)
            .ok_or_else(|| {
                format!(
                    "feature table {} targets unknown objects {}",
                    features.name, binding.objects
                )
            })?;
        if table.identity_column.as_deref() != Some(&binding.identity_column) {
            return Err(format!(
                "feature table {} has an incompatible identity column",
                features.name
            ));
        }
        let ids = table
            .ids
            .as_ref()
            .ok_or("feature target has no exact integer identities")?;
        if ids.iter().copied().collect::<BTreeSet<_>>().len() != ids.len() {
            return Err("feature target has ambiguous duplicate identities".into());
        }
        let native_region = table_region(&root.join("tables").join(&table.name));
        // Native object tables store the region inside attributes.object_table.
        let object_meta: serde_json::Value =
            fs::read(root.join("tables").join(&table.name).join("zarr.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
        let declared = object_meta
            .pointer("/attributes/object_table/region")
            .and_then(|v| v.as_str())
            .and_then(|v| Path::new(v).file_name())
            .and_then(|v| v.to_str())
            .map(str::to_owned)
            .or(native_region);
        let mask_label = array
            .parent()
            .and_then(Path::file_name)
            .and_then(|v| v.to_str());
        if declared.as_deref() != mask_label {
            return Err("feature masks do not belong to the target objects".into());
        }
        if features
            .ids
            .iter()
            .any(|id| !table.rows_by_id.contains_key(id))
        {
            return Err(format!(
                "feature table {} contains unknown detection IDs",
                features.name
            ));
        }
        if binding.columns.len() != features.columns.len() {
            return Err("feature descriptors must match the published value columns".into());
        }
        for (name, values) in &features.columns {
            let metadata = binding
                .columns
                .get(name)
                .ok_or_else(|| format!("missing descriptor for {name}"))?;
            let reference = format!("{}::{name}", features.name);
            if table.columns.iter().any(|(name, _)| name == &reference) {
                return Err("duplicate feature reference".into());
            }
            let joined = ids
                .iter()
                .map(|id| {
                    features
                        .rows_by_id
                        .get(id)
                        .and_then(|row| values[*row])
                        .filter(|v| v.is_finite())
                        .unwrap_or(f64::NAN)
                })
                .collect();
            table
                .columns
                .push((reference.clone(), ColumnValues::Number(joined)));
            data.feature_metadata
                .insert((table.name.clone(), reference), metadata.clone());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::tracking_fixture;
    use super::*;

    fn publish(root: &Path, csv: &str) -> PathBuf {
        let array = root.join("labels/cells/0");
        fs::create_dir_all(&array).unwrap();
        fs::write(array.join("zarr.json"), b"mask revision one").unwrap();
        let table = root.join("tables/fluorescence");
        fs::create_dir_all(&table).unwrap();
        let descriptor = serde_json::json!({"label":"Green total", "unit":"camera count", "source":"Green", "statistic":"sum", "producer":"test"});
        fs::write(
            table.join(".zattrs"),
            serde_json::to_vec(&serde_json::json!({
                "rozt_features": {"version":1, "objects":"cells", "identityColumn":"detection_id",
                    "masks":"labels/cells/0", "masksSha256":mask_digest(&array).unwrap(),
                    "columns":{"green_sum":descriptor,"all_missing":descriptor}}
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(table.join("table.csv"), csv).unwrap();
        // CSV fixture explicitly declares its mask region.
        fs::write(
            root.join("tables/cells/.zattrs"),
            r#"{"region":{"path":"../../labels/cells"}}"#,
        )
        .unwrap();
        array
    }

    #[test]
    fn joins_exact_ids_keeps_zero_and_null_and_only_published_features() {
        let root = tracking_fixture();
        publish(
            root.path(),
            "detection_id,green_sum,all_missing\n2,7,\n1,0,\n",
        );
        let store = FeatureStore::default();
        let manifest = store.manifest(root.path()).unwrap();
        let columns = &manifest
            .objects
            .iter()
            .find(|o| o.name == "cells")
            .unwrap()
            .columns;
        assert!(columns
            .iter()
            .any(|c| c.name == "fluorescence::all_missing" && c.range.is_none()));
        assert!(!columns.iter().any(|c| c.name.contains("phase_intensity")));
        assert_eq!(
            columns
                .iter()
                .find(|c| c.name == "fluorescence::green_sum")
                .unwrap()
                .feature
                .as_ref()
                .unwrap()
                .label,
            "Green total"
        );
        let lines = store
            .tracking_series(root.path(), "cells", &[1, 3], "fluorescence::green_sum")
            .unwrap();
        assert_eq!(
            lines[0].points.iter().map(|p| p.value).collect::<Vec<_>>(),
            vec![Some(0.0), Some(7.0)]
        );
        assert!(lines[1].points.iter().all(|p| p.value.is_none()));
    }

    #[test]
    fn rejects_duplicate_ids_and_stale_masks() {
        let root = tracking_fixture();
        let array = publish(
            root.path(),
            "detection_id,green_sum,all_missing\n1,2,\n1,3,\n",
        );
        assert!(FeatureStore::default()
            .manifest(root.path())
            .unwrap_err()
            .contains("duplicate measurement"));
        fs::write(
            root.path().join("tables/fluorescence/table.csv"),
            "detection_id,green_sum,all_missing\n1,2,\n",
        )
        .unwrap();
        fs::write(array.join("chunk"), b"changed masks").unwrap();
        assert!(FeatureStore::default()
            .manifest(root.path())
            .unwrap_err()
            .contains("mask revision differs"));
    }
}
