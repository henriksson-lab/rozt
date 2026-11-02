use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

use newvolim_protocol::{PlateDetail, PlateField, PlateTrackingResult, PlateWell};

use crate::plates::model::PlateRecord;

fn group_attributes(directory: &Path) -> Option<serde_json::Value> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let Ok(bytes) = std::fs::read(directory.join(file)) else {
            continue;
        };
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        return Some(if nested {
            metadata
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            metadata
        });
    }
    None
}

pub(crate) fn plate_detail(
    record: &PlateRecord,
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
) -> PlateDetail {
    let plate = &record.metadata;
    let directory = &record.directory;
    let dataset_of: HashMap<&PathBuf, &String> = datasets
        .iter()
        .filter(|(name, _)| !overlays.contains_key(*name))
        .map(|(name, path)| (path, name))
        .collect();
    let names = |key: &str| -> Vec<String> {
        plate
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let rows = names("rows");
    let columns = names("columns");
    let mut wells = Vec::new();
    for well in plate
        .get("wells")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(path) = well.get("path").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            continue;
        }
        let index = |key: &str, names: &[String]| {
            well.get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|i| names.get(i as usize).cloned())
        };
        let mut parts = path.split('/');
        let row = index("rowIndex", &rows).unwrap_or_else(|| parts.next().unwrap_or("").to_owned());
        let column = index("columnIndex", &columns)
            .unwrap_or_else(|| path.split('/').nth(1).unwrap_or("").to_owned());
        let well_root = directory.join(path);
        let images = group_attributes(&well_root)
            .and_then(|a| {
                a.pointer("/ome/well/images")
                    .or_else(|| a.pointer("/well/images"))
                    .cloned()
            })
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let mut fields = Vec::new();
        for image in images {
            let Some(field) = image.get("path").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let image_root = well_root.join(field).canonicalize().ok();
            let dataset = image_root
                .as_ref()
                .and_then(|p| dataset_of.get(p))
                .map(|n| (*n).clone());
            let read_tracking = |name: String, root: &Path| {
                let summary = std::fs::read_dir(root.join("tracking"))
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .find_map(|entry| {
                        std::fs::read(entry.path().join("tracking-summary.json"))
                            .ok()
                            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    })?;
                let count = |key: &str| {
                    summary
                        .pointer(&format!("/counts/{key}"))
                        .and_then(serde_json::Value::as_u64)
                };
                let objects = summary
                    .pointer("/outputs/detections")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|path| Path::new(path).file_name())
                    .and_then(|name| name.to_str())?
                    .to_owned();
                Some(PlateTrackingResult {
                    dataset: name,
                    objects,
                    tracks: count("tracks"),
                    detections: count("detections"),
                })
            };
            // Tracking normally lives in the field image itself. Separate overlay datasets are
            // still recognized for old data and isolated regression fixtures.
            let mut field_tracking: Vec<PlateTrackingResult> = image_root
                .as_deref()
                .zip(dataset.clone())
                .and_then(|(root, name)| read_tracking(name, root))
                .into_iter()
                .collect();
            field_tracking.extend(
                overlays
                    .iter()
                    .filter(|(name, _)| {
                        image_root.is_some() && datasets.get(*name) == image_root.as_ref()
                    })
                    .filter_map(|(name, root)| read_tracking(name.clone(), root)),
            );
            field_tracking.sort_by(|a, b| a.dataset.cmp(&b.dataset));
            fields.push(PlateField {
                path: field.to_owned(),
                dataset,
                tracking: field_tracking,
            });
        }
        wells.push(PlateWell {
            row,
            column,
            fields,
        });
    }
    PlateDetail {
        id: record.summary.id.clone(),
        name: record.summary.name.clone(),
        path: record.summary.path.clone(),
        rows,
        columns,
        wells,
    }
}
