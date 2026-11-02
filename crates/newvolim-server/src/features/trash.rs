use newvolim_protocol::TrashEntry;
use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use super::{model::DatasetFeatures, segmentation_summary::segmentation_summaries};
use super::{
    review::ReviewFeatures,
    store::{catalog::FeatureCatalog, query_store::ObjectQueryStore},
};

/// Owns recoverable segmentation deletion and the cache invalidation it requires.
#[derive(Clone)]
pub(crate) struct SegmentationTrash {
    pub(super) catalog: FeatureCatalog,
    pub(super) queries: ObjectQueryStore,
    review_service: ReviewFeatures,
}

impl SegmentationTrash {
    pub(super) fn new(
        catalog: FeatureCatalog,
        queries: ObjectQueryStore,
        review_service: ReviewFeatures,
    ) -> Self {
        Self {
            catalog,
            queries,
            review_service,
        }
    }

    fn dataset(&self, root: &Path) -> Result<Arc<DatasetFeatures>, String> {
        self.catalog.dataset(root)
    }

    fn validate_feature_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            Err("invalid segmentation name".into())
        } else {
            Ok(())
        }
    }

    fn invalidate(&self, root: &Path) -> Result<(), String> {
        self.catalog.invalidate_dataset(root)?;
        self.queries.invalidate_dataset(root)?;
        self.review_service.invalidate_dataset(root)
    }
    pub fn trash_segmentation(&self, root: &Path, name: &str) -> Result<TrashEntry, String> {
        Self::recover_trash(root)?;
        Self::validate_feature_name(name)?;
        let data = self.dataset(root)?;
        let result = segmentation_summaries(root, &data)
            .into_iter()
            .find(|result| result.name == name)
            .ok_or("segmentation result does not exist")?;
        let label_name = result.label;
        let object_name = result.objects;
        let label = label_name
            .as_ref()
            .map(|name| root.join("labels").join(name));
        let objects = object_name
            .as_ref()
            .map(|name| root.join("tables").join(name));
        if label.as_ref().is_none_or(|path| !path.exists())
            && objects.as_ref().is_none_or(|path| !path.exists())
        {
            return Err("segmentation result does not exist".into());
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis();
        let id = format!("{stamp}-{name}");
        let temporary = root.join(".rozt-trash").join(format!(".{id}.tmp"));
        let final_path = root.join(".rozt-trash").join(&id);
        fs::create_dir_all(&temporary).map_err(|e| e.to_string())?;
        let entry = TrashEntry {
            id: id.clone(),
            name: name.into(),
            labels: label.as_ref().is_some_and(|path| path.exists()),
            objects: objects.as_ref().is_some_and(|path| path.exists()),
            label_name: label_name.clone(),
            object_name: object_name.clone(),
        };
        fs::write(
            temporary.join("entry.json"),
            serde_json::to_vec_pretty(&entry).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let mut moved_label = false;
        if let Some(label) = label.as_ref().filter(|path| path.exists()) {
            fs::create_dir_all(temporary.join("labels")).map_err(|e| e.to_string())?;
            fs::rename(
                label,
                temporary
                    .join("labels")
                    .join(label_name.as_deref().expect("label name exists")),
            )
            .map_err(|e| e.to_string())?;
            moved_label = true;
        }
        let mut moved_objects = false;
        if let Some(objects) = objects.as_ref().filter(|path| path.exists()) {
            fs::create_dir_all(temporary.join("tables")).map_err(|e| e.to_string())?;
            if let Err(error) = fs::rename(
                objects,
                temporary
                    .join("tables")
                    .join(object_name.as_deref().expect("object name exists")),
            ) {
                if moved_label {
                    let _ = fs::rename(
                        temporary
                            .join("labels")
                            .join(label_name.as_deref().expect("label name exists")),
                        label.as_ref().expect("label path exists"),
                    );
                }
                let _ = fs::remove_dir_all(&temporary);
                return Err(error.to_string());
            }
            moved_objects = true;
        }
        let rollback = || {
            if moved_objects {
                if let (Some(source), Some(target)) = (
                    entry
                        .object_name
                        .as_ref()
                        .map(|name| temporary.join("tables").join(name)),
                    objects.as_ref(),
                ) {
                    let _ = fs::rename(source, target);
                }
            }
            if moved_label {
                if let (Some(source), Some(target)) = (
                    entry
                        .label_name
                        .as_ref()
                        .map(|name| temporary.join("labels").join(name)),
                    label.as_ref(),
                ) {
                    let _ = fs::rename(source, target);
                }
            }
            let _ = fs::remove_dir_all(&temporary);
        };
        if let Err(error) = fs::rename(&temporary, &final_path) {
            rollback();
            return Err(error.to_string());
        }
        self.invalidate(root)?;
        Ok(entry)
    }

    pub fn trash_entries(&self, root: &Path) -> Result<Vec<TrashEntry>, String> {
        Self::recover_trash(root)?;
        let directory = root.join(".rozt-trash");
        let mut entries = Vec::new();
        let Ok(children) = fs::read_dir(directory) else {
            return Ok(entries);
        };
        for child in children.flatten() {
            let path = child.path().join("entry.json");
            if let Ok(bytes) = fs::read(path) {
                if let Ok(entry) = serde_json::from_slice(&bytes) {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|a: &TrashEntry, b| b.id.cmp(&a.id));
        Ok(entries)
    }

    pub fn restore_segmentation(&self, root: &Path, id: &str) -> Result<TrashEntry, String> {
        Self::recover_trash(root)?;
        Self::validate_feature_name(id)?;
        let source = root.join(".rozt-trash").join(id);
        let entry: TrashEntry = serde_json::from_slice(
            &fs::read(source.join("entry.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Self::validate_feature_name(&entry.name)?;
        let label_name = entry.label_name.as_deref().unwrap_or(&entry.name);
        let object_name = entry.object_name.as_deref().unwrap_or(&entry.name);
        Self::validate_feature_name(label_name)?;
        Self::validate_feature_name(object_name)?;
        let label_source = source.join("labels").join(label_name);
        let table_source = source.join("tables").join(object_name);
        let label_target = root.join("labels").join(label_name);
        let table_target = root.join("tables").join(object_name);
        if entry.labels && label_target.exists() {
            return Err("label destination already exists".into());
        }
        if entry.objects && table_target.exists() {
            return Err("object destination already exists".into());
        }
        if entry.labels {
            fs::create_dir_all(label_target.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::rename(&label_source, &label_target).map_err(|e| e.to_string())?;
        }
        if entry.objects {
            fs::create_dir_all(table_target.parent().unwrap()).map_err(|e| e.to_string())?;
            if let Err(error) = fs::rename(&table_source, &table_target) {
                if entry.labels {
                    let _ = fs::rename(&label_target, &label_source);
                }
                return Err(error.to_string());
            }
        }
        fs::remove_dir_all(source).map_err(|e| e.to_string())?;
        self.invalidate(root)?;
        Ok(entry)
    }

    pub(super) fn recover_trash(root: &Path) -> Result<(), String> {
        let directory = root.join(".rozt-trash");
        let Ok(children) = fs::read_dir(&directory) else {
            return Ok(());
        };
        for child in children.flatten() {
            let temporary = child.path();
            let Some(file_name) = temporary.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !file_name.starts_with('.') || !file_name.ends_with(".tmp") {
                continue;
            }
            let Ok(bytes) = fs::read(temporary.join("entry.json")) else {
                continue;
            };
            let entry: TrashEntry =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            if entry.labels {
                let name = entry.label_name.as_deref().unwrap_or(&entry.name);
                let source = root.join("labels").join(name);
                let target = temporary.join("labels").join(name);
                if source.exists() && !target.exists() {
                    fs::create_dir_all(target.parent().expect("label trash parent"))
                        .map_err(|e| e.to_string())?;
                    fs::rename(source, target).map_err(|e| e.to_string())?;
                }
            }
            if entry.objects {
                let name = entry.object_name.as_deref().unwrap_or(&entry.name);
                let source = root.join("tables").join(name);
                let target = temporary.join("tables").join(name);
                if source.exists() && !target.exists() {
                    fs::create_dir_all(target.parent().expect("table trash parent"))
                        .map_err(|e| e.to_string())?;
                    fs::rename(source, target).map_err(|e| e.to_string())?;
                }
            }
            let final_path = directory.join(&entry.id);
            if !final_path.exists() {
                fs::rename(&temporary, final_path).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}
