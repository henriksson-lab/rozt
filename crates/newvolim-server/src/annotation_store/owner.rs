use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use newvolim_portable::session::LocalSession;
use newvolim_protocol::{
    properties::ports::{PropertyMutationPort, PropertyMutationReceipt},
    AnnotationLayerKind, AnnotationSaveReport, LandmarkCoordinateSystem, PropertyPatch,
    RoiSaveReport, RoiTableSummary,
};

use crate::{session_store::SessionStore, versioned_document::next_durable_revision};

use super::{
    anndata,
    binding_cache::AnnotationBindingCache,
    interchange::qupath_geojson,
    layer::AnnotationLayer,
    model::{
        validate_annotation, validate_landmark_coordinate_system, AnnotationDatasetKey,
        AnnotationDisplayItem, MAX_ANNOTATION_BYTES,
    },
    persistence::{
        atomic_write_file, load_dataset, safe_name, with_retained_annotation_group,
        write_group_metadata_locked, write_roi_group_metadata_locked,
    },
    roi::{
        is_axis_aligned_roi, roi_backend, roi_row_to_annotation, roi_rows_from_csv,
        roi_rows_from_json, roi_rows_from_parquet, table_attributes, RoiScale,
    },
    state::AnnotationDataset,
};

#[derive(Debug)]
pub(crate) enum AnnotationPropertyMutationError {
    Conflict(String),
    Invalid(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AnnotationPropertyMutationErrorKind {
    Conflict,
    Invalid,
}

impl AnnotationPropertyMutationError {
    pub(crate) fn kind(&self) -> AnnotationPropertyMutationErrorKind {
        match self {
            Self::Conflict(_) => AnnotationPropertyMutationErrorKind::Conflict,
            Self::Invalid(_) => AnnotationPropertyMutationErrorKind::Invalid,
        }
    }
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Conflict(message) | Self::Invalid(message) => message,
        }
    }
}

impl std::fmt::Display for AnnotationPropertyMutationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(message) | Self::Invalid(message) => out.write_str(message),
        }
    }
}

#[derive(Clone, Default)]
pub struct AnnotationStore {
    pub(super) datasets: Arc<Mutex<HashMap<AnnotationDatasetKey, AnnotationDataset>>>,
    pub(super) bindings: Arc<Mutex<AnnotationBindingCache>>,
    pub(super) prepared_bindings: Arc<Mutex<HashMap<Vec<u8>, LocalSession>>>,
    pub(super) authority: SessionStore,
}

impl AnnotationStore {
    pub(crate) fn with_session_authority(authority: SessionStore) -> Self {
        Self {
            authority,
            ..Self::default()
        }
    }

    pub(super) fn with_dataset<T>(
        &self,
        dataset: &str,
        root: &Path,
        action: impl FnOnce(&mut AnnotationDataset) -> Result<T, String>,
    ) -> Result<T, String> {
        let key = AnnotationDatasetKey::new(&self.authority, dataset, root)?;
        let mut guard = self
            .datasets
            .lock()
            .map_err(|_| "annotation store lock poisoned".to_owned())?;
        if !guard.contains_key(&key) {
            guard.insert(key.clone(), load_dataset(&key.canonical_root)?);
        }
        action(guard.get_mut(&key).expect("dataset was inserted"))
    }

    /// Retire annotation state together with the dataset publication that supplied it. Both the
    /// old and replacement roots are passed by catalog publication, so same-name remaps cannot
    /// inherit stale layers or prepared scene bindings.
    pub fn invalidate_roots(&self, roots: &HashSet<PathBuf>) -> Result<(), String> {
        if roots.is_empty() {
            return Ok(());
        }
        let canonical = roots
            .iter()
            .map(|root| root.canonicalize().unwrap_or_else(|_| root.clone()))
            .collect::<HashSet<_>>();
        self.datasets
            .lock()
            .map_err(|_| "annotation store lock poisoned".to_owned())?
            .retain(|key, _| !canonical.contains(&key.canonical_root));
        self.bindings
            .lock()
            .map_err(|_| "annotation binding cache lock poisoned".to_owned())?
            .clear();
        self.prepared_bindings
            .lock()
            .map_err(|_| "prepared annotation cache lock poisoned".to_owned())?
            .clear();
        Ok(())
    }

    pub(super) fn with_dataset_mut<T>(
        &self,
        dataset: &str,
        root: &Path,
        action: impl FnOnce(&mut AnnotationDataset) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = self.with_dataset(dataset, root, |state| {
            let result = action(state)?;
            state.revision =
                next_durable_revision(state.revision).map_err(|error| error.to_string())?;
            Ok(result)
        })?;
        if let Ok(mut bindings) = self.bindings.lock() {
            bindings.clear();
        }
        if let Ok(mut bindings) = self.prepared_bindings.lock() {
            bindings.clear();
        }
        Ok(result)
    }

    pub(crate) fn revision(&self, dataset: &str, root: &Path) -> Result<u64, String> {
        self.with_dataset(dataset, root, |state| Ok(state.revision))
    }

    pub(crate) fn cached_binding(&self, key: &[u8]) -> Option<Arc<Vec<AnnotationDisplayItem>>> {
        self.bindings.lock().ok()?.get(key)
    }

    pub(crate) fn cache_binding(&self, key: Vec<u8>, value: Arc<Vec<AnnotationDisplayItem>>) {
        if let Ok(mut bindings) = self.bindings.lock() {
            bindings.insert(key, value);
        }
    }

    pub(crate) fn cached_prepared_binding(&self, key: &[u8]) -> Option<LocalSession> {
        self.prepared_bindings.lock().ok()?.get(key).cloned()
    }

    pub(crate) fn cache_prepared_binding(&self, key: Vec<u8>, value: LocalSession) {
        if let Ok(mut bindings) = self.prepared_bindings.lock() {
            // The ordinary display cache has the same small working-set intent. Avoid retaining
            // full scene recipes for an unbounded sequence of movie visibility combinations.
            if bindings.len() >= 32 && !bindings.contains_key(&key) {
                bindings.clear();
            }
            bindings.insert(key, value);
        }
    }

    pub fn layers(&self, dataset: &str, root: &Path) -> Result<Vec<AnnotationLayer>, String> {
        self.with_dataset(dataset, root, |state| Ok(state.layers.clone()))
    }

    pub fn create(
        &self,
        dataset: &str,
        root: &Path,
        name: String,
        kind: AnnotationLayerKind,
        source_revision: String,
        coordinate_system: Option<LandmarkCoordinateSystem>,
    ) -> Result<AnnotationLayer, String> {
        let name = safe_name(&name)?;
        if let Some(coordinate_system) = coordinate_system.as_ref() {
            validate_landmark_coordinate_system(coordinate_system)?;
        }
        match (kind, coordinate_system.as_ref()) {
            (AnnotationLayerKind::Landmark, Some(coordinate_system))
                if coordinate_system.dataset_id == dataset
                    && coordinate_system.source_revision == source_revision => {}
            (AnnotationLayerKind::Landmark, Some(_)) => {
                return Err(
                    "landmark layer coordinate system does not identify this dataset revision"
                        .into(),
                );
            }
            (AnnotationLayerKind::Landmark, None) => {
                return Err("landmark layers require an explicit coordinate system".into());
            }
            (AnnotationLayerKind::Annotation, Some(_)) => {
                return Err(
                    "ordinary annotation layers cannot declare a landmark coordinate system".into(),
                );
            }
            (AnnotationLayerKind::Annotation, None) => {}
        }
        self.with_dataset_mut(dataset, root, |state| {
            if state.layers.iter().any(|layer| layer.name == name) {
                return Err("annotation layer name already exists".into());
            }
            let id = state.next_layer_id;
            state.next_layer_id += 1;
            let mut layer = AnnotationLayer::new(id, name, vec![]);
            layer.kind = kind;
            layer.dataset_id = dataset.to_owned();
            layer.source_revision = source_revision;
            layer.coordinate_system = coordinate_system;
            state.layers.push(layer.clone());
            Ok(layer)
        })
    }

    /// Remove a layer from this session. Saved files remain in the dataset and can be opened
    /// again after a restart, matching the viewer's layer removal rather than file deletion.
    pub fn remove_layer(&self, dataset: &str, root: &Path, id: u64) -> Result<(), String> {
        self.with_dataset_mut(dataset, root, |state| {
            let old_len = state.layers.len();
            state.layers.retain(|layer| layer.id != id);
            if state.layers.len() == old_len {
                Err("annotation layer not found".into())
            } else {
                Ok(())
            }
        })
    }

    pub fn edit<T>(
        &self,
        dataset: &str,
        root: &Path,
        id: u64,
        action: impl FnOnce(&mut AnnotationLayer) -> Result<T, String>,
    ) -> Result<T, String> {
        self.with_dataset_mut(dataset, root, |state| {
            let layer = state
                .layers
                .iter_mut()
                .find(|layer| layer.id == id)
                .ok_or("annotation layer not found")?;
            action(layer)
        })
    }

    /// Atomic typed-property mutation. The expected revision is checked while the dataset lock is
    /// held; stale patches cannot cross annotation replacement/removal, which advance the same
    /// layer token. No-op patches preserve both revisions and render caches.
    pub(crate) fn patch_annotation_properties(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        expected_revision: u64,
        patch: PropertyPatch,
    ) -> Result<PropertyMutationReceipt<u64>, AnnotationPropertyMutationError> {
        // Resolve immutable source identity outside the annotation lock. Legacy descriptors may
        // predate these fields, but adoption is committed only together with a fully validated
        // patch below.
        let needs_source_revision = self
            .with_dataset(dataset, root, |state| {
                state
                    .layers
                    .iter()
                    .find(|layer| layer.id == layer_id)
                    .map(|layer| layer.source_revision.is_empty())
                    .ok_or_else(|| "annotation layer not found".to_owned())
            })
            .map_err(AnnotationPropertyMutationError::Invalid)?;
        let canonical_source_revision = if needs_source_revision {
            Some(
                self.authority
                    .revision_for(dataset, root)
                    .map_err(AnnotationPropertyMutationError::Invalid)?,
            )
        } else {
            None
        };
        let receipt = self.with_dataset(dataset, root, |state| {
            let index = state
                .layers
                .iter()
                .position(|layer| layer.id == layer_id)
                .ok_or("annotation layer not found")?;
            let mut next = state.layers[index].clone();
            if next.dataset_id.is_empty() {
                next.dataset_id = dataset.to_owned();
            }
            if next.source_revision.is_empty() {
                next.source_revision = canonical_source_revision
                    .clone()
                    .ok_or("annotation source revision is unavailable")?;
            }
            if expected_revision != next.property_revision {
                return Ok(Err(AnnotationPropertyMutationError::Conflict(format!(
                    "annotation property revision conflict: expected {expected_revision}, current {}",
                    next.property_revision
                ))));
            }
            let receipt = next.patch_properties(expected_revision, patch)?;
            if receipt.changed {
                state.layers[index] = next;
                state.revision =
                    next_durable_revision(state.revision).map_err(|error| error.to_string())?;
            }
            Ok(Ok(receipt))
        })
        .map_err(AnnotationPropertyMutationError::Invalid)??;
        if receipt.changed {
            if let Ok(mut bindings) = self.bindings.lock() {
                bindings.clear();
            }
            if let Ok(mut bindings) = self.prepared_bindings.lock() {
                bindings.clear();
            }
        }
        Ok(receipt)
    }

    pub(crate) fn annotation_property_mutation<'a>(
        &'a self,
        dataset: &'a str,
        root: &'a Path,
        layer_id: u64,
    ) -> AnnotationPropertyMutation<'a> {
        AnnotationPropertyMutation {
            store: self,
            dataset,
            root,
            layer_id,
        }
    }

    pub fn save(&self, dataset: &str, root: &Path, id: u64) -> Result<String, String> {
        let name = self.edit(dataset, root, id, |layer| Ok(layer.name.clone()))?;
        self.save_named(dataset, root, id, &name)
    }

    pub(super) fn save_named(
        &self,
        dataset: &str,
        root: &Path,
        id: u64,
        name: &str,
    ) -> Result<String, String> {
        let name = safe_name(name)?;
        self.edit(dataset, root, id, |layer| {
            with_retained_annotation_group(root, "annotations", &name, |path, parent| {
                let target = path.join("annotations.geojson");
                let bytes =
                    qupath_geojson::write_document(&layer.annotations, &layer.qupath_foreign)
                        .map_err(|error| error.to_string())?;
                atomic_write_file(&target, &bytes)?;
                let descriptor = serde_json::to_vec_pretty(&layer.descriptor())
                    .map_err(|error| error.to_string())?;
                atomic_write_file(&path.join("rozt-layer.json"), &descriptor)?;
                write_group_metadata_locked(root, &name, &parent)?;
                Ok(())
            })?;
            layer.dirty = false;
            Ok(root
                .join("annotations")
                .join(&name)
                .join("annotations.geojson")
                .display()
                .to_string())
        })
    }

    /// Export axis-aligned physical bounding boxes in ngio's CSV ROI table convention. The
    /// report makes every geometry downgrade visible to the caller before it treats this table
    /// as equivalent to the lossless GeoJSON.
    pub fn save_roi_csv(
        &self,
        dataset: &str,
        root: &Path,
        id: u64,
        session: &LocalSession,
    ) -> Result<RoiSaveReport, String> {
        let name = self.edit(dataset, root, id, |layer| Ok(format!("{}_roi", layer.name)))?;
        self.save_roi_csv_named(dataset, root, id, session, &name)
    }

    pub(super) fn save_roi_csv_named(
        &self,
        dataset: &str,
        root: &Path,
        id: u64,
        session: &LocalSession,
        name: &str,
    ) -> Result<RoiSaveReport, String> {
        let name = safe_name(name)?;
        self.edit(dataset, root, id, |layer| {
            if layer.annotations.iter().any(|a| {
                matches!(
                    a.semantic,
                    Some(newvolim_protocol::AnnotationSemantic::Graph(_))
                )
            }) {
                return Err(
                    "ROI boxes cannot preserve graph topology; export graph GeoJSON instead".into(),
                );
            }
            let mut writer = csv::Writer::from_writer(Vec::new());
            writer
                .write_record([
                    "FieldIndex",
                    "x_micrometer",
                    "y_micrometer",
                    "z_micrometer",
                    "len_x_micrometer",
                    "len_y_micrometer",
                    "len_z_micrometer",
                    "t_second",
                    "len_t_second",
                    "class",
                ])
                .map_err(|error| error.to_string())?;
            let mut flattened = 0;
            for item in layer.annotations.iter() {
                let Some([x0, y0, x1, y1]) = item.bounds() else {
                    continue;
                };
                if !is_axis_aligned_roi(item) {
                    flattened += 1;
                }
                let a = session
                    .voxel_point_physical_f64([x0, y0, item.plane.z as f64])
                    .map_err(|error| error.to_string())?;
                let b = session
                    .voxel_point_physical_f64([x1, y1, item.plane.z as f64 + item.z_extent as f64])
                    .map_err(|error| error.to_string())?;
                writer
                    .write_record([
                        format!("roi_{}", item.id),
                        a[0].min(b[0]).to_string(),
                        a[1].min(b[1]).to_string(),
                        a[2].min(b[2]).to_string(),
                        (a[0] - b[0]).abs().to_string(),
                        (a[1] - b[1]).abs().to_string(),
                        (a[2] - b[2]).abs().to_string(),
                        item.plane.t.to_string(),
                        item.t_extent.to_string(),
                        item.label.clone(),
                    ])
                    .map_err(|error| error.to_string())?;
            }
            let bytes = writer.into_inner().map_err(|error| error.to_string())?;
            with_retained_annotation_group(root, "tables", &name, |path, parent| {
                let target = path.join("table.csv");
                atomic_write_file(&target, &bytes)?;
                write_roi_group_metadata_locked(root, &name, &parent)?;
                Ok(())
            })?;
            Ok(RoiSaveReport {
                target: root
                    .join("tables")
                    .join(&name)
                    .join("table.csv")
                    .display()
                    .to_string(),
                flattened,
            })
        })
    }

    /// Save to a named set in this dataset and remember that target for the next Save.
    pub fn save_to(
        &self,
        dataset: &str,
        root: &Path,
        id: u64,
        session: &LocalSession,
        target: &str,
    ) -> Result<AnnotationSaveReport, String> {
        let (group, name) = target
            .split_once('/')
            .ok_or("target must be annotations/<name> or tables/<name>")?;
        let name = safe_name(name)?;
        let rows = self.edit(dataset, root, id, |layer| Ok(layer.annotations.len()))?;
        let (path, format, flattened) = match group {
            "annotations" => (self.save_named(dataset, root, id, &name)?, "geojson", 0),
            "tables" => {
                let report = self.save_roi_csv_named(dataset, root, id, session, &name)?;
                (report.target, "roi_table", report.flattened)
            }
            _ => return Err("target must be annotations/<name> or tables/<name>".into()),
        };
        self.edit(dataset, root, id, |layer| {
            layer.save_target = format!("{group}/{name}");
            layer.dirty = false;
            Ok(())
        })?;
        Ok(AnnotationSaveReport {
            target: path,
            format: format.into(),
            flattened,
            rows: rows as u64,
        })
    }

    pub fn replace_from_geojson(
        &self,
        dataset: &str,
        root: &Path,
        id: u64,
        bytes: &[u8],
    ) -> Result<AnnotationLayer, String> {
        if bytes.len() > MAX_ANNOTATION_BYTES {
            return Err("GeoJSON exceeds 128 MiB".into());
        }
        let parsed = qupath_geojson::parse_document(bytes).map_err(|error| error.to_string())?;
        for item in &parsed.annotations {
            validate_annotation(item)?;
        }
        self.edit(dataset, root, id, |layer| {
            let replacement_revision = next_durable_revision(layer.property_revision)
                .map_err(|error| error.to_string())?;
            let mut next = AnnotationLayer::new(id, layer.name.clone(), parsed.annotations);
            next.dirty = true;
            next.visible = layer.visible;
            next.save_target = layer.save_target.clone();
            next.kind = layer.kind;
            next.schema_version = layer.schema_version;
            next.dataset_id = layer.dataset_id.clone();
            next.source_revision = layer.source_revision.clone();
            next.property_revision = replacement_revision;
            next.qupath_foreign = parsed.foreign_collection;
            next.coordinate_system = layer.coordinate_system.clone();
            for item in next.annotations.iter() {
                next.validate_item(item)?;
            }
            *layer = next.clone();
            Ok(next)
        })
    }

    pub fn roi_tables(root: &Path) -> Result<Vec<RoiTableSummary>, String> {
        let dir = root.join("tables");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut tables = Vec::new();
        for entry in fs::read_dir(dir).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if safe_name(&name).is_err()
                || !entry
                    .file_type()
                    .map_err(|error| error.to_string())?
                    .is_dir()
            {
                continue;
            }
            let attrs = table_attributes(&entry.path())?;
            if !matches!(
                attrs.get("type").and_then(serde_json::Value::as_str),
                Some("roi_table" | "masking_roi_table")
            ) {
                continue;
            }
            let backend = roi_backend(&attrs).to_string();
            tables.push(RoiTableSummary {
                name,
                supported: matches!(backend.as_str(), "csv" | "json" | "parquet" | "anndata"),
                backend,
            });
        }
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(tables)
    }

    pub fn import_roi_table(
        &self,
        dataset: &str,
        root: &Path,
        session: &LocalSession,
        name: &str,
    ) -> Result<AnnotationLayer, String> {
        let name = safe_name(name)?;
        let path = root.join("tables").join(&name);
        if fs::symlink_metadata(&path)
            .map_err(|error| error.to_string())?
            .file_type()
            .is_symlink()
            || !path
                .canonicalize()
                .map_err(|error| error.to_string())?
                .starts_with(root.canonicalize().map_err(|error| error.to_string())?)
        {
            return Err("ROI table escapes the configured dataset".into());
        }
        let attrs = table_attributes(&path)?;
        if !matches!(
            attrs.get("type").and_then(serde_json::Value::as_str),
            Some("roi_table" | "masking_roi_table")
        ) {
            return Err("table is not an ROI table".into());
        }
        let backend = roi_backend(&attrs);
        let scale = RoiScale::from_attributes(&attrs)?;
        let payload = |filename: &str| -> Result<Vec<u8>, String> {
            let file = path.join(filename);
            if !file
                .canonicalize()
                .map_err(|error| error.to_string())?
                .starts_with(root.canonicalize().map_err(|error| error.to_string())?)
            {
                return Err("ROI table payload escapes the configured dataset".into());
            }
            fs::read(file).map_err(|error| error.to_string())
        };
        let rows = match backend {
            "csv" => roi_rows_from_csv(&payload("table.csv")?)?,
            "json" => roi_rows_from_json(&payload("table.json")?)?,
            "parquet" => roi_rows_from_parquet(&payload("table.parquet")?)?,
            "anndata" => anndata::roi_rows_from_anndata(root, &name)?,
            other => {
                return Err(format!(
                    "ROI table backend {other} is not supported by this importer"
                ));
            }
        };
        let annotations = rows
            .into_iter()
            .map(|row| roi_row_to_annotation(&row, session, scale))
            .collect::<Result<Vec<_>, _>>()?;
        self.with_dataset_mut(dataset, root, |state| {
            let candidate = format!("roi_{name}");
            let mut layer_name = candidate.clone();
            let mut suffix = 2;
            while state.layers.iter().any(|layer| layer.name == layer_name) {
                layer_name = format!("{candidate}_{suffix}");
                suffix += 1;
            }
            let id = state.next_layer_id;
            state.next_layer_id += 1;
            let mut layer = AnnotationLayer::new(id, layer_name, annotations);
            layer.dirty = true;
            layer.save_target = format!("tables/{name}");
            state.layers.push(layer.clone());
            Ok(layer)
        })
    }
}

/// Narrow property mutation port over annotation persistence. This is intentionally not a
/// repository-wide generic store and is not consulted by any renderer.
pub(crate) struct AnnotationPropertyMutation<'a> {
    store: &'a AnnotationStore,
    dataset: &'a str,
    root: &'a Path,
    layer_id: u64,
}

impl PropertyMutationPort for AnnotationPropertyMutation<'_> {
    type Error = AnnotationPropertyMutationError;
    type Revision = u64;

    fn patch_properties(
        &self,
        expected: Self::Revision,
        patch: PropertyPatch,
    ) -> Result<PropertyMutationReceipt<Self::Revision>, Self::Error> {
        self.store.patch_annotation_properties(
            self.dataset,
            self.root,
            self.layer_id,
            expected,
            patch,
        )
    }
}
