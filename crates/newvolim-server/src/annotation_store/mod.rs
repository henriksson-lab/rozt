//! Dataset-scoped editable QuPath annotation layers. Edits remain in memory until Save.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use fs2::FileExt;
use newvolim_portable::session::LocalSession;
use newvolim_protocol::{AnnotationLayerKind, LandmarkCoordinateSystem};
use newvolim_protocol::{AnnotationSaveReport, RoiSaveReport, RoiTableSummary};
use newvolim_scene::{
    authoring::{containing_parent, Annotation},
    Annotation as SceneAnnotation,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::session_store::SessionStore;

mod anndata;
pub(crate) mod interchange;
mod roi_model;

use interchange::qupath_geojson;

use roi_model::RoiRow;

pub(crate) const MAX_ANNOTATION_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationLayer {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    /// Immutable annotation revision shared by API snapshots and render bindings. Edits use
    /// `Arc::make_mut`, so an ordinary read of a large trace graph never clones its topology.
    pub annotations: Arc<Vec<Annotation>>,
    pub dirty: bool,
    pub save_target: String,
    #[serde(default)]
    pub kind: AnnotationLayerKind,
    #[serde(default = "annotation_layer_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub dataset_id: String,
    #[serde(default)]
    pub source_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_system: Option<LandmarkCoordinateSystem>,
    #[serde(skip)]
    next_id: u64,
}

const fn annotation_layer_schema_version() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnnotationLayerDescriptor {
    kind: AnnotationLayerKind,
    schema_version: u32,
    dataset_id: String,
    source_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coordinate_system: Option<LandmarkCoordinateSystem>,
}

impl AnnotationLayer {
    pub fn wire(&self) -> newvolim_protocol::AnnotationLayerWire<Vec<Annotation>> {
        newvolim_protocol::AnnotationLayerWire {
            id: self.id,
            name: self.name.clone(),
            visible: self.visible,
            annotations: self.annotations.as_ref().clone(),
            dirty: self.dirty,
            save_target: self.save_target.clone(),
            kind: self.kind,
            schema_version: self.schema_version,
            dataset_id: self.dataset_id.clone(),
            source_revision: self.source_revision.clone(),
            coordinate_system: self.coordinate_system.clone(),
        }
    }

    fn new(id: u64, name: String, annotations: Vec<Annotation>) -> Self {
        // GeoJSON parser IDs are row indices. Standard generated landmark IDs
        // preserve stable numeric ownership across reloads, including deletions.
        let preferred: Vec<Option<u64>> = annotations
            .iter()
            .map(|item| {
                item.semantic.as_ref().and_then(|semantic| match semantic {
                    newvolim_protocol::AnnotationSemantic::Graph(_) => None,
                    newvolim_protocol::AnnotationSemantic::Landmark(landmark) => landmark
                        .landmark_id
                        .strip_prefix("landmark-")
                        .and_then(|id| id.parse::<u64>().ok())
                        .filter(|&id| id > 0 && id < u64::MAX),
                })
            })
            .collect();
        let reserved: HashSet<u64> = preferred.iter().flatten().copied().collect();
        let mut used = HashSet::new();
        let mut available = 1;
        let assigned: Vec<u64> = preferred
            .into_iter()
            .map(|preferred| {
                if let Some(id) = preferred.filter(|id| used.insert(*id)) {
                    return id;
                }
                while reserved.contains(&available) || used.contains(&available) {
                    available += 1;
                }
                used.insert(available);
                available
            })
            .collect();
        let next_id = assigned
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let annotations = annotations
            .into_iter()
            .enumerate()
            .map(|(index, mut item)| {
                item.parent = item
                    .parent
                    .and_then(|old| assigned.get(old as usize).copied());
                item.id = assigned[index];
                item
            })
            .collect::<Vec<_>>();
        let save_target = format!("annotations/{name}");
        Self {
            id,
            name,
            visible: true,
            annotations: Arc::new(annotations),
            dirty: false,
            save_target,
            kind: AnnotationLayerKind::Annotation,
            schema_version: annotation_layer_schema_version(),
            dataset_id: String::new(),
            source_revision: String::new(),
            coordinate_system: None,
            next_id,
        }
    }

    fn descriptor(&self) -> AnnotationLayerDescriptor {
        AnnotationLayerDescriptor {
            kind: self.kind,
            schema_version: self.schema_version,
            dataset_id: self.dataset_id.clone(),
            source_revision: self.source_revision.clone(),
            coordinate_system: self.coordinate_system.clone(),
        }
    }

    pub(crate) fn add(&mut self, mut item: Annotation) -> Result<Annotation, String> {
        if self.annotations.len() >= 100_000 {
            return Err("annotation layer exceeds 100,000 objects".into());
        }
        self.validate_item(&item)?;
        item.parent = containing_parent(&self.annotations, &item);
        item.id = self.next_id;
        if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) =
            item.semantic.as_mut()
        {
            if landmark.landmark_id.trim().is_empty() {
                landmark.landmark_id = format!("landmark-{}", item.id);
            }
        }
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or("annotation IDs exhausted")?;
        Arc::make_mut(&mut self.annotations).push(item.clone());
        self.dirty = true;
        Ok(item)
    }

    pub(crate) fn update(&mut self, id: u64, mut item: Annotation) -> Result<Annotation, String> {
        self.validate_item(&item)?;
        let slot = Arc::make_mut(&mut self.annotations)
            .iter_mut()
            .find(|old| old.id == id)
            .ok_or("annotation not found")?;
        item.id = id;
        item.parent = slot.parent;
        *slot = item.clone();
        self.dirty = true;
        Ok(item)
    }

    pub(crate) fn remove(&mut self, id: u64) -> Result<(), String> {
        let parent = self
            .annotations
            .iter()
            .find(|item| item.id == id)
            .ok_or("annotation not found")?
            .parent;
        let annotations = Arc::make_mut(&mut self.annotations);
        annotations.retain(|item| item.id != id);
        for item in annotations {
            if item.parent == Some(id) {
                item.parent = parent;
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn detach(&mut self, id: u64) -> Result<(), String> {
        let item = Arc::make_mut(&mut self.annotations)
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or("annotation not found")?;
        item.parent = None;
        self.dirty = true;
        Ok(())
    }

    pub(crate) fn renest(&mut self) {
        let original = self.annotations.as_ref().clone();
        for item in Arc::make_mut(&mut self.annotations) {
            let mut without = original.clone();
            without.retain(|other| {
                other.id != item.id && !is_descendant(&original, other.id, item.id)
            });
            item.parent = containing_parent(&without, item);
        }
        self.dirty = true;
    }

    pub(crate) fn replace_items(&mut self, items: Vec<Annotation>) -> Result<(), String> {
        if items.len() > 100_000 {
            return Err("annotation layer exceeds 100,000 objects".into());
        }
        let mut ids = std::collections::HashSet::new();
        for item in &items {
            self.validate_item(item)?;
            if item.id == 0 || !ids.insert(item.id) {
                return Err("annotation IDs must be unique and nonzero".into());
            }
        }
        if items
            .iter()
            .any(|item| item.parent.is_some_and(|parent| !ids.contains(&parent)))
        {
            return Err("annotation parent ID does not exist".into());
        }
        self.next_id = items
            .iter()
            .map(|item| item.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("annotation IDs exhausted")?;
        self.annotations = Arc::new(items);
        self.dirty = true;
        Ok(())
    }

    fn validate_item(&self, item: &Annotation) -> Result<(), String> {
        validate_annotation(item)?;
        match (self.kind, &item.semantic) {
            (
                AnnotationLayerKind::Landmark,
                Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)),
            ) => validate_landmark(&landmark, self.coordinate_system.as_ref()),
            (AnnotationLayerKind::Landmark, _) => {
                Err("landmark layers accept only typed landmark observations".into())
            }
            (
                AnnotationLayerKind::Annotation,
                Some(newvolim_protocol::AnnotationSemantic::Graph(graph)),
            ) => {
                graph.validate()?;
                if graph.coordinate_system.dataset_id != self.dataset_id
                    || graph.coordinate_system.source_revision != self.source_revision
                {
                    return Err("trace graph coordinate system does not identify its source dataset revision".into());
                }
                Ok(())
            }
            (AnnotationLayerKind::Annotation, Some(_)) => {
                Err("typed landmark observations require a landmark layer".into())
            }
            (AnnotationLayerKind::Annotation, None) => Ok(()),
        }
    }
}

fn is_descendant(items: &[Annotation], child: u64, ancestor: u64) -> bool {
    let mut current = Some(child);
    for _ in 0..items.len() {
        current = current
            .and_then(|id| items.iter().find(|item| item.id == id))
            .and_then(|item| item.parent);
        if current == Some(ancestor) {
            return true;
        }
        if current.is_none() {
            break;
        }
    }
    false
}

fn validate_annotation(item: &Annotation) -> Result<(), String> {
    if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
        graph.validate()?;
        if item.dense_region || item.stroke_width.is_some() {
            return Err(
                "trace graphs are network geometry, not dense regions or pixel-supervision strokes"
                    .into(),
            );
        }
    }
    let mut count = 0;
    let mut valid = true;
    item.geometry.for_each_point(&mut |point| {
        count += 1;
        valid &= point.iter().all(|coordinate| coordinate.is_finite());
    });
    let limit = if matches!(
        item.semantic,
        Some(newvolim_protocol::AnnotationSemantic::Graph(_))
    ) {
        2_000_000
    } else {
        65_536
    };
    if !valid || count == 0 || count > limit {
        return Err(
            "annotation coordinates must be finite and within the annotation point budget".into(),
        );
    }
    if item
        .stroke_width
        .is_some_and(|width| !width.is_finite() || width <= 0.0)
    {
        return Err("stroke width must be positive and finite".into());
    }
    if item.measurements.values().any(|value| !value.is_finite()) {
        return Err("measurements must be finite".into());
    }
    Ok(())
}

fn validate_landmark(
    landmark: &newvolim_protocol::LandmarkData,
    layer_coordinate_system: Option<&LandmarkCoordinateSystem>,
) -> Result<(), String> {
    let coordinates: &[f64] = match &landmark.position {
        newvolim_protocol::LandmarkPosition::D2 { coordinates } => coordinates,
        newvolim_protocol::LandmarkPosition::D3 { coordinates } => coordinates,
    };
    if coordinates.iter().any(|value| !value.is_finite()) {
        return Err("landmark coordinates must be finite".into());
    }
    validate_landmark_coordinate_system(&landmark.coordinate_system)?;
    if landmark.coordinate_system.axes.len() != coordinates.len() {
        return Err("landmark coordinate axes and units must match its dimensionality".into());
    }
    if let Some(expected) = layer_coordinate_system {
        if expected != &landmark.coordinate_system {
            return Err("landmark coordinate system differs from its layer".into());
        }
    }
    if landmark.confidence.is_some_and(|value| !value.is_finite()) {
        return Err("landmark confidence must be finite".into());
    }
    Ok(())
}

fn validate_landmark_coordinate_system(
    coordinate_system: &LandmarkCoordinateSystem,
) -> Result<(), String> {
    use newvolim_protocol::Axis3;

    if coordinate_system.id.trim().is_empty()
        || coordinate_system.dataset_id.trim().is_empty()
        || coordinate_system.source_revision.trim().is_empty()
    {
        return Err("landmark coordinate-system identity and source revision are required".into());
    }
    if coordinate_system.units.len() != coordinate_system.axes.len()
        || !matches!(
            coordinate_system.axes.as_slice(),
            [Axis3::X, Axis3::Y] | [Axis3::X, Axis3::Y, Axis3::Z]
        )
    {
        return Err("landmark coordinate systems must declare canonical XY or XYZ axes and one unit per axis".into());
    }
    Ok(())
}

#[derive(Default)]
struct AnnotationDataset {
    layers: Vec<AnnotationLayer>,
    next_layer_id: u64,
    revision: u64,
}

pub(crate) type AnnotationDisplayItem = (
    SceneAnnotation,
    bool,
    Option<bool>,
    newvolim_protocol::ImageAnnotationOwner,
);

#[derive(Default)]
struct AnnotationBindingCache {
    entries: HashMap<Vec<u8>, Arc<Vec<AnnotationDisplayItem>>>,
    order: VecDeque<Vec<u8>>,
    total_items: usize,
}

impl AnnotationBindingCache {
    const MAX_ENTRIES: usize = 16;
    const MAX_ITEMS: usize = 200_000;

    fn get(&mut self, key: &[u8]) -> Option<Arc<Vec<AnnotationDisplayItem>>> {
        let value = self.entries.get(key).cloned()?;
        self.order.retain(|held| held.as_slice() != key);
        self.order.push_back(key.to_vec());
        Some(value)
    }

    fn insert(&mut self, key: Vec<u8>, value: Arc<Vec<AnnotationDisplayItem>>) {
        if value.len() > Self::MAX_ITEMS {
            return;
        }
        if let Some(previous) = self.entries.remove(&key) {
            self.total_items = self.total_items.saturating_sub(previous.len());
            self.order.retain(|held| held != &key);
        }
        while self.entries.len() >= Self::MAX_ENTRIES
            || self.total_items.saturating_add(value.len()) > Self::MAX_ITEMS
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_items = self.total_items.saturating_sub(removed.len());
            }
        }
        self.total_items = self.total_items.saturating_add(value.len());
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_items = 0;
    }
}

#[derive(Clone, Default)]
pub struct AnnotationStore {
    datasets: Arc<Mutex<HashMap<AnnotationDatasetKey, AnnotationDataset>>>,
    bindings: Arc<Mutex<AnnotationBindingCache>>,
    prepared_bindings: Arc<Mutex<HashMap<Vec<u8>, LocalSession>>>,
    authority: SessionStore,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct AnnotationDatasetKey {
    dataset: newvolim_protocol::CanonicalDatasetId,
    canonical_root: PathBuf,
    publication: newvolim_protocol::PinnedDatasetVersion,
    source_revision: String,
}

impl AnnotationDatasetKey {
    fn new(authority: &SessionStore, _dataset: &str, root: &Path) -> Result<Self, String> {
        let canonical_root = root
            .canonicalize()
            .map_err(|error| format!("resolve annotation root {}: {error}", root.display()))?;
        let dataset = crate::dataset_identity::stable_dataset_id(&canonical_root)?;
        let (publication, source_revision) = authority.source_authority(dataset.as_str(), root)?;
        Ok(Self {
            dataset,
            canonical_root,
            publication,
            source_revision,
        })
    }
}

impl AnnotationStore {
    pub(super) fn with_session_authority(authority: SessionStore) -> Self {
        Self {
            authority,
            ..Self::default()
        }
    }

    fn with_dataset<T>(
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

    fn with_dataset_mut<T>(
        &self,
        dataset: &str,
        root: &Path,
        action: impl FnOnce(&mut AnnotationDataset) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = self.with_dataset(dataset, root, |state| {
            let result = action(state)?;
            state.revision = state.revision.wrapping_add(1);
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

    pub fn save(&self, dataset: &str, root: &Path, id: u64) -> Result<String, String> {
        let name = self.edit(dataset, root, id, |layer| Ok(layer.name.clone()))?;
        self.save_named(dataset, root, id, &name)
    }

    fn save_named(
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
                    qupath_geojson::write(&layer.annotations).map_err(|error| error.to_string())?;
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

    fn save_roi_csv_named(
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
            rows,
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
        let parsed = qupath_geojson::parse(bytes).map_err(|error| error.to_string())?;
        for item in &parsed {
            validate_annotation(item)?;
        }
        self.edit(dataset, root, id, |layer| {
            let mut next = AnnotationLayer::new(id, layer.name.clone(), parsed);
            next.dirty = true;
            next.visible = layer.visible;
            next.save_target = layer.save_target.clone();
            next.kind = layer.kind;
            next.schema_version = layer.schema_version;
            next.dataset_id = layer.dataset_id.clone();
            next.source_revision = layer.source_revision.clone();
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

fn table_attributes(path: &Path) -> Result<serde_json::Value, String> {
    let v3 = path.join("zarr.json");
    if v3.is_file() {
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(v3).map_err(|error| error.to_string())?)
                .map_err(|error: serde_json::Error| error.to_string())?;
        Ok(metadata.get("attributes").cloned().unwrap_or_default())
    } else {
        let v2 = path.join(".zattrs");
        if v2.is_file() {
            serde_json::from_slice(&fs::read(v2).map_err(|error| error.to_string())?)
                .map_err(|error: serde_json::Error| error.to_string())
        } else {
            Ok(serde_json::Value::Null)
        }
    }
}

fn roi_backend(attrs: &serde_json::Value) -> &str {
    match attrs
        .get("backend")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("csv")
    {
        "experimental_csv_v1" => "csv",
        "experimental_json_v1" => "json",
        "experimental_parquet_v1" => "parquet",
        "anndata_v1" => "anndata",
        other => other,
    }
}

/// The source viewer records how its level-zero pixels became table file units. When present,
/// that declared mapping takes precedence over the currently opened image's NGFF transform.
#[derive(Clone, Copy)]
struct RoiScale {
    voxel_xyz: [f64; 3],
    seconds: f64,
}

impl RoiScale {
    fn from_attributes(attrs: &serde_json::Value) -> Result<Option<Self>, String> {
        let Some(ours) = attrs.get("omezarr_viewer") else {
            return Ok(None);
        };
        let Some(zyx) = ours.get("world_pixel_size_zyx") else {
            return Ok(None);
        };
        let zyx: [f64; 3] = serde_json::from_value(zyx.clone())
            .map_err(|_| "ROI table has invalid world_pixel_size_zyx")?;
        if zyx.iter().any(|value| !value.is_finite() || *value <= 0.0) {
            return Err("ROI table pixel scale must be positive and finite".into());
        }
        let seconds = ours
            .get("world_seconds_per_frame")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(1.0);
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err("ROI table time scale must be positive and finite".into());
        }
        Ok(Some(Self {
            voxel_xyz: [zyx[2], zyx[1], zyx[0]],
            seconds,
        }))
    }
}

fn roi_rows_from_csv(bytes: &[u8]) -> Result<Vec<RoiRow>, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let headers = reader
        .headers()
        .map_err(|error| error.to_string())?
        .iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    reader
        .records()
        .map(|record| {
            let record = record.map_err(|error| error.to_string())?;
            Ok(headers
                .iter()
                .cloned()
                .zip(record.iter().map(str::to_string))
                .collect())
        })
        .collect()
}

fn roi_rows_from_json(bytes: &[u8]) -> Result<Vec<RoiRow>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let stringify = |value: &serde_json::Value| {
        value
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string())
    };
    match value {
        serde_json::Value::Array(rows) => rows
            .into_iter()
            .map(|row| {
                let object = row.as_object().ok_or("JSON ROI rows must be objects")?;
                Ok(object
                    .iter()
                    .map(|(key, value)| (key.clone(), stringify(value)))
                    .collect())
            })
            .collect(),
        serde_json::Value::Object(columns) => {
            let count = columns
                .values()
                .filter_map(serde_json::Value::as_array)
                .map(Vec::len)
                .max()
                .unwrap_or(0);
            Ok((0..count)
                .map(|index| {
                    columns
                        .iter()
                        .filter_map(|(key, values)| {
                            values
                                .as_array()
                                .and_then(|values| values.get(index))
                                .map(|value| (key.clone(), stringify(value)))
                        })
                        .collect()
                })
                .collect())
        }
        _ => Err("JSON ROI table must be rows or columns".into()),
    }
}

fn roi_rows_from_parquet(bytes: &[u8]) -> Result<Vec<RoiRow>, String> {
    use parquet::file::reader::{FileReader, SerializedFileReader};
    use parquet::record::Field;
    let reader = SerializedFileReader::new(bytes::Bytes::copy_from_slice(bytes))
        .map_err(|error| error.to_string())?;
    reader
        .get_row_iter(None)
        .map_err(|error| error.to_string())?
        .map(|row| {
            let row = row.map_err(|error| error.to_string())?;
            Ok(row
                .get_column_iter()
                .map(|(name, field)| {
                    let value = match field {
                        Field::Null => String::new(),
                        Field::Str(text) => text.clone(),
                        other => other.to_string(),
                    };
                    (name.clone(), value)
                })
                .collect())
        })
        .collect()
}

fn roi_row_to_annotation(
    row: &RoiRow,
    session: &LocalSession,
    scale: Option<RoiScale>,
) -> Result<Annotation, String> {
    let number = |name: &str| -> Result<f64, String> {
        row.get(name)
            .ok_or_else(|| format!("ROI table lacks {name}"))?
            .parse::<f64>()
            .map_err(|_| format!("ROI table has invalid {name}"))
    };
    if row.contains_key("__voxel_x") {
        let (x, y, z) = (
            number("__voxel_x")?,
            number("__voxel_y")?,
            number("__voxel_z")?,
        );
        if [x, y, z].iter().any(|value| !value.is_finite()) {
            return Err("AnnData spatial position must be finite".into());
        }
        return Ok(Annotation {
            geometry: newvolim_scene::authoring::Geometry::Point([x, y]),
            plane: newvolim_scene::authoring::Plane::at(z.round() as i32, 0),
            label: row
                .get("class")
                .or_else(|| row.get("label"))
                .cloned()
                .unwrap_or_default(),
            ..Annotation::default()
        });
    }
    let (x, y, z) = (
        number("x_micrometer")?,
        number("y_micrometer")?,
        number("z_micrometer")?,
    );
    let (lx, ly, lz) = (
        number("len_x_micrometer")?,
        number("len_y_micrometer")?,
        number("len_z_micrometer")?,
    );
    if [x, y, z, lx, ly, lz].iter().any(|value| !value.is_finite())
        || [lx, ly, lz].iter().any(|value| *value < 0.0)
    {
        return Err("ROI table has non-finite or negative bounds".into());
    }
    let (a, b) = if let Some(scale) = scale {
        let [sx, sy, sz] = scale.voxel_xyz;
        (
            [x / sx, y / sy, z / sz],
            [(x + lx) / sx, (y + ly) / sy, (z + lz) / sz],
        )
    } else {
        (
            session
                .physical_point_voxel_xyz_f64([x, y, z])
                .map_err(|error| error.to_string())?,
            session
                .physical_point_voxel_xyz_f64([x + lx, y + ly, z + lz])
                .map_err(|error| error.to_string())?,
        )
    };
    let geometry = if (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9 {
        newvolim_scene::authoring::Geometry::Point([a[0], a[1]])
    } else {
        newvolim_scene::authoring::Geometry::rect(a[0], a[1], b[0], b[1])
    };
    let z_start = a[2].round().max(0.0) as i32;
    let z_extent = (b[2] - a[2]).abs().round().max(0.0) as u32;
    Ok(Annotation {
        geometry,
        plane: newvolim_scene::authoring::Plane::at(
            z_start,
            (number("t_second").unwrap_or(0.0) / scale.map_or(1.0, |scale| scale.seconds)).round()
                as i32,
        ),
        z_extent,
        t_extent: (number("len_t_second").unwrap_or(0.0) / scale.map_or(1.0, |scale| scale.seconds))
            .round()
            .max(0.0) as u32,
        label: row
            .get("class")
            .or_else(|| row.get("label"))
            .cloned()
            .unwrap_or_default(),
        ..Annotation::default()
    })
}

fn is_axis_aligned_roi(item: &Annotation) -> bool {
    use newvolim_scene::authoring::Geometry;
    match &item.geometry {
        Geometry::Point(_) => true,
        Geometry::Polygon(rings) if !item.is_ellipse && rings.len() == 1 && rings[0].len() == 5 => {
            let p = &rings[0];
            p[0] == p[4]
                && p[0][1] == p[1][1]
                && p[1][0] == p[2][0]
                && p[2][1] == p[3][1]
                && p[3][0] == p[0][0]
        }
        _ => false,
    }
}

static METADATA_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no UTF-8 file name", path.display()))?;
    let temporary = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        METADATA_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .map_err(|error| format!("create {}: {error}", temporary.display()))?;
    output
        .write_all(bytes)
        .and_then(|()| output.sync_all())
        .map_err(|error| format!("write {}: {error}", temporary.display()))?;
    drop(output);
    fs::rename(&temporary, path).map_err(|error| format!("publish {}: {error}", path.display()))?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("sync {}: {error}", parent.display()))
}

fn with_group_metadata_lock<T>(
    parent: &Path,
    action: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let lock_path = parent.join(".rozt-metadata.lock");
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("open {}: {error}", lock_path.display()))?;
    lock.lock_exclusive()
        .map_err(|error| format!("lock {}: {error}", lock_path.display()))?;
    action()
}

fn with_retained_annotation_group<T>(
    root: &Path,
    group: &str,
    name: &str,
    action: impl FnOnce(&Path, &Path) -> Result<T, String>,
) -> Result<T, String> {
    let root_capability = crate::filesystem_capability::RetainedDirectory::open(root)?;
    let parent_capability = root_capability.descendant(Path::new(group), true)?;
    let parent = parent_capability.anchored_path();
    if parent.as_os_str().is_empty() {
        return Err("anchored annotation writes are unsupported on this platform".into());
    }
    with_group_metadata_lock(&parent, || {
        let name_os = std::ffi::OsStr::new(name);
        if !parent_capability.child_exists(name_os)? {
            parent_capability.create_child_directory(name_os)?;
        }
        let child_capability = parent_capability.descendant(Path::new(name), false)?;
        let child = child_capability.anchored_path();
        action(&child, &parent)
    })
}

fn write_roi_group_metadata_locked(root: &Path, name: &str, parent: &Path) -> Result<(), String> {
    let set = parent.join(name);
    let v3 = root.join("zarr.json").is_file();
    let parent_file = parent.join(if v3 { "zarr.json" } else { ".zattrs" });
    let mut parent_metadata: serde_json::Value = if parent_file.exists() {
        serde_json::from_slice(&fs::read(&parent_file).map_err(|error| error.to_string())?)
            .map_err(|error: serde_json::Error| error.to_string())?
    } else if v3 {
        serde_json::json!({"zarr_format":3,"node_type":"group","attributes":{}})
    } else {
        serde_json::json!({})
    };
    let listed = if v3 {
        &mut parent_metadata["attributes"]["tables"]
    } else {
        &mut parent_metadata["tables"]
    };
    let mut names = listed.as_array().cloned().unwrap_or_default();
    if !names.iter().any(|value| value.as_str() == Some(name)) {
        names.push(serde_json::json!(name));
    }
    *listed = serde_json::Value::Array(names);
    atomic_write_file(
        &parent_file,
        &serde_json::to_vec_pretty(&parent_metadata).map_err(|error| error.to_string())?,
    )?;
    let attrs = serde_json::json!({"type":"roi_table", "table_version":"1", "backend":"csv", "index_key":"FieldIndex", "index_type":"str"});
    if v3 {
        atomic_write_file(
            &set.join("zarr.json"),
            &serde_json::to_vec_pretty(
                &serde_json::json!({"zarr_format":3,"node_type":"group","attributes":attrs}),
            )
            .map_err(|error| error.to_string())?,
        )?;
    } else {
        atomic_write_file(&parent.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(&set.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(
            &set.join(".zattrs"),
            &serde_json::to_vec_pretty(&attrs).map_err(|error| error.to_string())?,
        )?;
    }
    Ok(())
}

fn write_group_metadata_locked(root: &Path, name: &str, parent: &Path) -> Result<(), String> {
    let set = parent.join(name);
    let v3 = root.join("zarr.json").is_file();
    let attrs = serde_json::json!({
        "type": "geojson_annotations", "version": "1", "dialect": "qupath",
        "coordinate_space": {"axes": ["x", "y"], "units": "pixel", "level": 0, "origin": "top-left", "y_axis": "down"},
        "extensions": ["zExtent", "tExtent", "strokeWidth", "denseRegion"],
        "supervision": {"default": "sparse", "dense_within": "denseRegion"},
        "rasterisation": {"stroke": "pixels within strokeWidth/2 of the path", "cap": "round", "join": "round",
            "region": "even-odd over the rings; ring 0 is the exterior", "sampling": "4x4 subsamples per pixel, on at 7 of 16 or more",
            "pixel_centre": "the integer coordinate", "sampling_applies_to": ["stroke", "region"],
            "fill_and_stroke": "union", "collision": "highest shape id", "level": 0},
        "written_by": "newvolim"
    });
    let parent_file = parent.join(if v3 { "zarr.json" } else { ".zattrs" });
    let mut parent_metadata: serde_json::Value = if parent_file.exists() {
        serde_json::from_slice(&fs::read(&parent_file).map_err(|error| error.to_string())?)
            .map_err(|error: serde_json::Error| error.to_string())?
    } else if v3 {
        serde_json::json!({"zarr_format":3,"node_type":"group","attributes":{}})
    } else {
        serde_json::json!({})
    };
    let listed = if v3 {
        &mut parent_metadata["attributes"]["annotations"]
    } else {
        &mut parent_metadata["annotations"]
    };
    let mut names = listed.as_array().cloned().unwrap_or_default();
    if !names.iter().any(|value| value.as_str() == Some(name)) {
        names.push(serde_json::json!(name));
    }
    *listed = serde_json::Value::Array(names);
    atomic_write_file(
        &parent_file,
        &serde_json::to_vec_pretty(&parent_metadata).map_err(|error| error.to_string())?,
    )?;
    if v3 {
        atomic_write_file(
            &set.join("zarr.json"),
            &serde_json::to_vec_pretty(
                &serde_json::json!({"zarr_format":3,"node_type":"group","attributes":attrs}),
            )
            .map_err(|error| error.to_string())?,
        )?;
    } else {
        atomic_write_file(&parent.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(&set.join(".zgroup"), b"{\"zarr_format\":2}")?;
        atomic_write_file(
            &set.join(".zattrs"),
            &serde_json::to_vec_pretty(&attrs).map_err(|error| error.to_string())?,
        )?;
    }
    Ok(())
}

fn safe_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 120
        || name
            .chars()
            .any(|ch| ch == '/' || ch == '\\' || ch.is_control())
    {
        return Err(
            "layer name must be 1–120 characters without path separators or controls".into(),
        );
    }
    Ok(name.into())
}

fn load_dataset(root: &Path) -> Result<AnnotationDataset, String> {
    let mut state = AnnotationDataset::default();
    let dir = root.join("annotations");
    if !dir.exists() {
        return Ok(state);
    }
    let mut entries = fs::read_dir(&dir)
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    // NGFF lists annotation groups in save/creation order. Shared views bind their
    // numeric layer slots in that order; alphabetic directory order reattached those
    // slots to unrelated layers after restart (for example vessels -> landmark tracks).
    // Unlisted legacy groups retain a deterministic alphabetical fallback.
    let metadata_file = dir.join(if root.join("zarr.json").is_file() {
        "zarr.json"
    } else {
        ".zattrs"
    });
    let declared = if metadata_file.is_file() {
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&metadata_file).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let list = if metadata.get("attributes").is_some() {
            &metadata["attributes"]["annotations"]
        } else {
            &metadata["annotations"]
        };
        list.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    entries.sort_by_key(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (
            declared
                .iter()
                .position(|n| n == &name)
                .unwrap_or(usize::MAX),
            name,
        )
    });
    let root = root.canonicalize().map_err(|error| error.to_string())?;
    let candidates = entries
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            match entry.file_type() {
                Ok(kind) if safe_name(&name).is_ok() && kind.is_dir() => {
                    Some(Ok((name, entry.path())))
                }
                Ok(_) => None,
                Err(error) => Some(Err(error.to_string())),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Each layer is an independent file. Large datasets commonly contain several alternative
    // graph results; parsing their GeoJSON serially made the first viewer request wait for the
    // sum of every parser. Rayon preserves the sorted candidate order while using the server's
    // bounded worker pool, and IDs are assigned deterministically afterward.
    let loaded = candidates
        .par_iter()
        .map(|(name, path)| load_annotation_layer(&root, name, path))
        .collect::<Vec<_>>();
    for layer in loaded {
        let Some(mut layer) = layer? else { continue };
        layer.id = state.next_layer_id;
        state.next_layer_id += 1;
        state.layers.push(layer);
    }
    Ok(state)
}

fn load_annotation_layer(
    canonical_root: &Path,
    name: &str,
    directory: &Path,
) -> Result<Option<AnnotationLayer>, String> {
    let file = directory.join("annotations.geojson");
    if !file.is_file() {
        return Ok(None);
    }
    if !file
        .canonicalize()
        .map_err(|error| error.to_string())?
        .starts_with(canonical_root)
    {
        return Err(format!("{} escapes the configured dataset", file.display()));
    }
    if fs::metadata(&file)
        .map_err(|error| error.to_string())?
        .len()
        > MAX_ANNOTATION_BYTES as u64
    {
        return Err(format!("{} exceeds 128 MiB", file.display()));
    }
    let bytes = fs::read(&file).map_err(|error| error.to_string())?;
    let rows =
        qupath_geojson::parse(&bytes).map_err(|error| format!("{}: {error}", file.display()))?;
    let mut layer = AnnotationLayer::new(0, name.to_owned(), rows);
    let descriptor_file = directory.join("rozt-layer.json");
    if descriptor_file.is_file() {
        if !descriptor_file
            .canonicalize()
            .map_err(|error| error.to_string())?
            .starts_with(canonical_root)
        {
            return Err(format!(
                "{} escapes the configured dataset",
                descriptor_file.display()
            ));
        }
        let descriptor: AnnotationLayerDescriptor =
            serde_json::from_slice(&fs::read(&descriptor_file).map_err(|error| error.to_string())?)
                .map_err(|error| format!("{}: {error}", descriptor_file.display()))?;
        layer.kind = descriptor.kind;
        layer.schema_version = descriptor.schema_version;
        layer.dataset_id = descriptor.dataset_id;
        layer.source_revision = descriptor.source_revision;
        layer.coordinate_system = descriptor.coordinate_system;
    }
    Ok(Some(layer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_scene::authoring::{Geometry, Plane};

    #[test]
    fn annotation_cache_is_root_qualified_and_publication_invalidation_retires_it() {
        let temporary = tempfile::tempdir().unwrap();
        let first = temporary.path().join("first.zarr");
        let second = temporary.path().join("second.zarr");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let store = AnnotationStore::default();
        store.layers("ds_fixture", &first).unwrap();
        store.layers("ds_fixture", &second).unwrap();
        assert_eq!(store.datasets.lock().unwrap().len(), 2);
        store
            .invalidate_roots(&HashSet::from([first.canonicalize().unwrap()]))
            .unwrap();
        let retained = store.datasets.lock().unwrap();
        assert_eq!(retained.len(), 1);
        assert_eq!(
            retained.keys().next().unwrap().canonical_root,
            second.canonicalize().unwrap()
        );
    }

    #[test]
    fn annotation_cache_does_not_reuse_an_old_dataset_publication() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("image.zarr");
        fs::create_dir_all(&root).unwrap();
        let store = AnnotationStore::default();
        store.layers("alias", &root).unwrap();
        let first = store
            .datasets
            .lock()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        store
            .authority
            .evict_dataset(first.dataset.as_str(), &root)
            .unwrap();
        store.layers("another-alias", &root).unwrap();
        let keys = store.datasets.lock().unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys
            .keys()
            .any(|key| key.dataset == first.dataset && key.publication != first.publication));
    }

    #[test]
    fn annotation_reload_preserves_declared_layer_order() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(
            root.join("zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let parent = root.join("annotations");
        fs::create_dir(&parent).unwrap();
        fs::write(parent.join("zarr.json"), br#"{"zarr_format":3,"node_type":"group","attributes":{"annotations":["z_vessels","a_landmarks"]}}"#).unwrap();
        for name in ["a_landmarks", "z_vessels"] {
            let path = parent.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(
                path.join("annotations.geojson"),
                br#"{"type":"FeatureCollection","features":[]}"#,
            )
            .unwrap();
        }
        let loaded = load_dataset(root).unwrap();
        assert_eq!(loaded.layers[0].name, "z_vessels");
        assert_eq!(loaded.layers[0].id, 0);
        assert_eq!(loaded.layers[1].name, "a_landmarks");
        assert_eq!(loaded.layers[1].id, 1);
        let second = load_dataset(root).unwrap();
        assert_eq!(
            second
                .layers
                .iter()
                .map(|l| (&l.name, l.id))
                .collect::<Vec<_>>(),
            loaded
                .layers
                .iter()
                .map(|l| (&l.name, l.id))
                .collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn trace_graph_persistence_preserves_topology_and_rejects_wrong_source() {
        use newvolim_protocol::AnnotationSemantic;
        let root = tempfile::tempdir().unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "sample",
                root.path(),
                "traces".into(),
                AnnotationLayerKind::Annotation,
                "rev-1".into(),
                None,
            )
            .unwrap();
        let semantic:AnnotationSemantic=serde_json::from_value(serde_json::json!({"kind":"graph","data":{
            "graphId":"neurons-or-vessels","coordinateSystem":{"id":"source","datasetId":"sample","sourceRevision":"rev-1","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":[{"id":"a","position":[1.,2.,3.]},{"id":"b","position":[4.,5.,6.]}],
            "edges":[{"id":"ab","source":"a","target":"b"}]
        }})).unwrap();
        let item = Annotation {
            semantic: Some(semantic),
            locked: true,
            ..Default::default()
        };
        let saved = store
            .edit("sample", root.path(), layer.id, |layer| layer.add(item))
            .unwrap();
        store.save("sample", root.path(), layer.id).unwrap();
        let reopened = AnnotationStore::default()
            .layers("sample", root.path())
            .unwrap();
        assert_eq!(reopened[0].annotations[0].semantic, saved.semantic);
        let mut wrong = saved.clone();
        if let Some(AnnotationSemantic::Graph(g)) = &mut wrong.semantic {
            g.coordinate_system.source_revision = "other-revision".into();
        }
        assert!(store
            .edit("sample", root.path(), layer.id, |layer| layer
                .update(saved.id, wrong.clone()))
            .is_err());
        let bytes = qupath_geojson::write(&[wrong]).unwrap();
        assert!(store
            .replace_from_geojson("sample", root.path(), layer.id, &bytes)
            .is_err());
        let mut wrong = saved;
        wrong.dense_region = true;
        assert!(store
            .edit("sample", root.path(), layer.id, |layer| layer
                .update(wrong.id, wrong))
            .is_err());
    }

    #[test]
    fn annotation_save_rejects_symlinked_group_before_creating_a_child() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("annotations")).unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "d",
                root.path(),
                "cells".into(),
                AnnotationLayerKind::Annotation,
                String::new(),
                None,
            )
            .unwrap();
        assert!(store
            .save("d", root.path(), layer.id)
            .unwrap_err()
            .contains("symlink"));
        assert!(!outside.path().join("cells").exists());
    }

    #[test]
    fn layers_nest_edit_save_and_reload_without_reusing_ids() {
        let root = tempfile::tempdir().unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "d",
                root.path(),
                "cells".into(),
                AnnotationLayerKind::Annotation,
                String::new(),
                None,
            )
            .unwrap();
        let parent = store
            .edit("d", root.path(), layer.id, |l| {
                l.add(Annotation::rect(0.0, 0.0, 10.0, 10.0, Plane::default()))
            })
            .unwrap();
        let child = store
            .edit("d", root.path(), layer.id, |l| {
                l.add(Annotation::point(5.0, 5.0, Plane::default()))
            })
            .unwrap();
        assert_eq!(child.parent, Some(parent.id));
        store
            .edit("d", root.path(), layer.id, |l| l.remove(parent.id))
            .unwrap();
        store
            .edit("d", root.path(), layer.id, |l| {
                let snapshot = l.annotations.clone();
                l.replace_items(snapshot.to_vec())
            })
            .unwrap();
        let third = store
            .edit("d", root.path(), layer.id, |l| {
                l.add(Annotation {
                    geometry: Geometry::Point([6.0, 6.0]),
                    ..Annotation::default()
                })
            })
            .unwrap();
        assert!(third.id > child.id);
        store.save("d", root.path(), layer.id).unwrap();
        let attrs: serde_json::Value = serde_json::from_slice(
            &fs::read(root.path().join("annotations/cells/.zattrs")).unwrap(),
        )
        .unwrap();
        assert_eq!(attrs["coordinate_space"]["units"], "pixel");
        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(root.path().join("annotations/.zattrs")).unwrap())
                .unwrap();
        assert_eq!(index["annotations"], serde_json::json!(["cells"]));
        let reopened = AnnotationStore::default().layers("d", root.path()).unwrap();
        assert_eq!(reopened[0].annotations.len(), 2);
        assert!(!reopened[0].dirty);
        assert_eq!(reopened[0].annotations[0].parent, None);
    }

    #[test]
    fn v3_save_declares_the_annotation_group_and_coordinate_space() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "v3",
                root.path(),
                "cell regions".into(),
                AnnotationLayerKind::Annotation,
                String::new(),
                None,
            )
            .unwrap();
        store.save("v3", root.path(), layer.id).unwrap();
        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(root.path().join("annotations/zarr.json")).unwrap())
                .unwrap();
        assert_eq!(
            index["attributes"]["annotations"],
            serde_json::json!(["cell regions"])
        );
        let metadata: serde_json::Value = serde_json::from_slice(
            &fs::read(root.path().join("annotations/cell regions/zarr.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata["attributes"]["type"], "geojson_annotations");
    }

    #[test]
    fn landmark_numeric_ids_survive_deleted_rows_and_do_not_get_reused() {
        use newvolim_protocol::{AnnotationSemantic, LandmarkData, LandmarkPosition};
        let fixture = |id: &str| Annotation {
            semantic: Some(AnnotationSemantic::Landmark(LandmarkData {
                landmark_id: id.into(),
                coordinate_system: LandmarkCoordinateSystem {
                    id: "native".into(),
                    dataset_id: "sample".into(),
                    source_revision: "revision".into(),
                    axes: vec![
                        newvolim_protocol::Axis3::X,
                        newvolim_protocol::Axis3::Y,
                        newvolim_protocol::Axis3::Z,
                    ],
                    units: vec![None; 3],
                    space: newvolim_protocol::LandmarkCoordinateSpace::LevelZeroVoxelCenter,
                },
                position: LandmarkPosition::D3 {
                    coordinates: [1., 2., 3.],
                },
                landmark_type: None,
                description: None,
                confidence: None,
                enabled: true,
            })),
            ..Annotation::default()
        };
        let mut layer = AnnotationLayer::new(
            1,
            "landmarks".into(),
            vec![fixture("landmark-2"), fixture("landmark-19")],
        );
        layer.kind = AnnotationLayerKind::Landmark;
        assert_eq!(
            layer.annotations.iter().map(|a| a.id).collect::<Vec<_>>(),
            vec![2, 19]
        );
        assert_eq!(layer.add(fixture("")).unwrap().id, 20);
        let semantic = layer.annotations.last().unwrap().semantic.as_ref().unwrap();
        let AnnotationSemantic::Landmark(landmark) = semantic else {
            panic!("expected landmark");
        };
        assert_eq!(landmark.landmark_id, "landmark-20");
        let reopened = AnnotationLayer::new(1, "landmarks".into(), layer.annotations.to_vec());
        assert_eq!(reopened.next_id, 21);
    }

    #[test]
    fn landmark_layer_persists_typed_coordinates_and_source_contract() {
        use newvolim_protocol::{
            AnnotationSemantic, Axis3, LandmarkCoordinateSpace, LandmarkData, LandmarkPosition,
        };

        let root = tempfile::tempdir().unwrap();
        let coordinate_system = LandmarkCoordinateSystem {
            id: "dataset:sample:level-zero-voxel-centres".into(),
            dataset_id: "sample".into(),
            source_revision: "revision-3".into(),
            axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
            units: vec![None; 3],
            space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
        };
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "sample",
                root.path(),
                "vessel landmarks".into(),
                AnnotationLayerKind::Landmark,
                "revision-3".into(),
                Some(coordinate_system.clone()),
            )
            .unwrap();
        let stored = store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.add(Annotation {
                    geometry: Geometry::Point([3.25, 4.5]),
                    semantic: Some(AnnotationSemantic::Landmark(LandmarkData {
                        landmark_id: String::new(),
                        coordinate_system: coordinate_system.clone(),
                        position: LandmarkPosition::D3 {
                            coordinates: [3.25, 4.5, 7.75],
                        },
                        landmark_type: Some("branch".into()),
                        description: None,
                        confidence: None,
                        enabled: true,
                    })),
                    ..Annotation::default()
                })
            })
            .unwrap();
        assert_eq!(
            stored
                .semantic
                .as_ref()
                .and_then(|semantic| match semantic {
                    AnnotationSemantic::Landmark(landmark) => Some(landmark.landmark_id.as_str()),
                    AnnotationSemantic::Graph(_) => None,
                }),
            Some("landmark-1")
        );
        store.save("sample", root.path(), layer.id).unwrap();
        let reopened = AnnotationStore::default()
            .layers("sample", root.path())
            .unwrap();
        assert_eq!(reopened[0].kind, AnnotationLayerKind::Landmark);
        assert_eq!(reopened[0].dataset_id, "sample");
        assert_eq!(reopened[0].source_revision, "revision-3");
        assert_eq!(reopened[0].coordinate_system, Some(coordinate_system));
        assert_eq!(reopened[0].annotations[0].semantic, stored.semantic);
    }

    #[test]
    fn annotation_edits_advance_revision_and_invalidate_display_bindings() {
        let root = tempfile::tempdir().unwrap();
        let store = AnnotationStore::default();
        assert_eq!(store.revision("sample", root.path()).unwrap(), 0);

        store.cache_binding(b"recipe-0".to_vec(), Arc::new(Vec::new()));
        assert!(store.cached_binding(b"recipe-0").is_some());
        let layer = store
            .create(
                "sample",
                root.path(),
                "regions".into(),
                AnnotationLayerKind::Annotation,
                String::new(),
                None,
            )
            .unwrap();
        assert_eq!(store.revision("sample", root.path()).unwrap(), 1);
        assert!(store.cached_binding(b"recipe-0").is_none());

        store.cache_binding(b"recipe-1".to_vec(), Arc::new(Vec::new()));
        store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.visible = false;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.revision("sample", root.path()).unwrap(), 2);
        assert!(store.cached_binding(b"recipe-1").is_none());
    }

    #[test]
    fn roi_csv_export_uses_physical_spacing_and_reports_flattened_polygons() {
        let root = tempfile::tempdir().unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        fs::copy(source.join("zarr.json"), root.path().join("zarr.json")).unwrap();
        for level in ["0", "1", "2"] {
            fs::create_dir(root.path().join(level)).unwrap();
            fs::copy(
                source.join(level).join("zarr.json"),
                root.path().join(level).join("zarr.json"),
            )
            .unwrap();
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "v3",
                root.path(),
                "regions".into(),
                AnnotationLayerKind::Annotation,
                String::new(),
                None,
            )
            .unwrap();
        let annotation = Annotation {
            geometry: Geometry::Polygon(vec![vec![[2.0, 3.0], [6.0, 3.0], [4.0, 7.0], [2.0, 3.0]]]),
            plane: Plane::at(2, 0),
            label: "mitotic, cell".into(),
            ..Annotation::default()
        };
        store
            .edit("v3", root.path(), layer.id, |layer| layer.add(annotation))
            .unwrap();
        let report = store
            .save_roi_csv("v3", root.path(), layer.id, &session)
            .unwrap();
        assert_eq!(report.flattened, 1);
        let mut reader =
            csv::Reader::from_path(root.path().join("tables/regions_roi/table.csv")).unwrap();
        let row = reader.records().next().unwrap().unwrap();
        assert_eq!(&row[0], "roi_1");
        assert_eq!(&row[1], "0.52");
        assert_eq!(&row[2], "0.78");
        assert_eq!(&row[4], "1.04");
        assert_eq!(&row[9], "mitotic, cell");
        assert_eq!(&row[6], "0", "a single Z plane has no further Z extent");
        assert_eq!(&row[8], "0", "a single timepoint has no further T extent");
        assert_eq!(
            AnnotationStore::roi_tables(root.path()).unwrap()[0].backend,
            "csv"
        );
        let imported = store
            .import_roi_table("v3", root.path(), &session, "regions_roi")
            .unwrap();
        assert_eq!(imported.annotations.len(), 1);
        assert_eq!(imported.annotations[0].bounds(), Some([2.0, 3.0, 6.0, 7.0]));
        assert_eq!(imported.annotations[0].label, "mitotic, cell");
        assert_eq!(imported.save_target, "tables/regions_roi");
        let saved = store
            .save_to("v3", root.path(), layer.id, &session, "annotations/curated")
            .unwrap();
        assert_eq!(saved.format, "geojson");
        assert_eq!(saved.flattened, 0);
        assert!(root
            .path()
            .join("annotations/curated/annotations.geojson")
            .is_file());
        assert_eq!(
            store.layers("v3", root.path()).unwrap()[0].save_target,
            "annotations/curated"
        );
        let saved = store
            .save_to("v3", root.path(), layer.id, &session, "tables/regions_flat")
            .unwrap();
        assert_eq!(saved.format, "roi_table");
        assert_eq!(saved.flattened, 1);
        assert!(root.path().join("tables/regions_flat/table.csv").is_file());
        assert_eq!(
            store.layers("v3", root.path()).unwrap()[0].save_target,
            "tables/regions_flat"
        );
    }

    #[test]
    fn roi_table_aliases_and_recorded_pixel_scale_follow_the_source_viewer() {
        assert_eq!(
            roi_backend(&serde_json::json!({"backend":"experimental_csv_v1"})),
            "csv"
        );
        assert_eq!(
            roi_backend(&serde_json::json!({"backend":"experimental_json_v1"})),
            "json"
        );
        assert_eq!(
            roi_backend(&serde_json::json!({"backend":"experimental_parquet_v1"})),
            "parquet"
        );
        assert_eq!(
            roi_backend(&serde_json::json!({"backend":"anndata_v1"})),
            "anndata"
        );
        assert_eq!(roi_backend(&serde_json::json!({})), "csv");
        let attrs = serde_json::json!({"omezarr_viewer":{"world_pixel_size_zyx":[2.0,5.0,2.0],"world_seconds_per_frame":2.0}});
        let scale = RoiScale::from_attributes(&attrs).unwrap();
        let row = RoiRow::from([
            ("x_micrometer".into(), "20".into()),
            ("y_micrometer".into(), "30".into()),
            ("z_micrometer".into(), "40".into()),
            ("len_x_micrometer".into(), "10".into()),
            ("len_y_micrometer".into(), "20".into()),
            ("len_z_micrometer".into(), "4".into()),
            ("t_second".into(), "6".into()),
            ("len_t_second".into(), "4".into()),
            ("class".into(), "cell".into()),
        ]);
        let item = roi_row_to_annotation(&row, &LocalSession::default(), scale).unwrap();
        assert_eq!(item.bounds(), Some([10.0, 6.0, 15.0, 10.0]));
        assert_eq!(item.plane, Plane::at(20, 3));
        assert_eq!((item.z_extent, item.t_extent), (2, 2));
        assert_eq!(item.label, "cell");
    }
}
