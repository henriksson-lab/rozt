//! Immutable manifests selecting accepted, corrected objects for model training.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use newvolim_protocol::{
    AnnotationDataSplit, AnnotationSnapshot, AnnotationSnapshotCreate, AnnotationSnapshotSample,
    AnnotationSnapshotSummary, SamWorkArea,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::sam_mask_store::SamMaskStore;

const SCHEMA_VERSION: u32 = 3;

#[derive(Clone, Default)]
pub struct AnnotationSnapshotStore {
    root: Option<Arc<PathBuf>>,
    snapshots: Arc<Mutex<HashMap<String, AnnotationSnapshot>>>,
}

impl AnnotationSnapshotStore {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let mut snapshots = HashMap::new();
        for entry in fs::read_dir(&root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_file()
            {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let snapshot: AnnotationSnapshot =
                serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                    .map_err(|error| {
                        format!("read annotation snapshot {}: {error}", path.display())
                    })?;
            validate_snapshot(&snapshot)?;
            if path.file_stem().and_then(|value| value.to_str()) != Some(&snapshot.snapshot_id) {
                return Err(format!(
                    "annotation snapshot filename disagrees with its ID: {}",
                    path.display()
                ));
            }
            snapshots.insert(snapshot.snapshot_id.clone(), snapshot);
        }
        Ok(Self {
            root: Some(Arc::new(root)),
            snapshots: Arc::new(Mutex::new(snapshots)),
        })
    }

    pub fn create<F>(
        &self,
        actor: &str,
        dataset: &str,
        dataset_revision_id: String,
        request: AnnotationSnapshotCreate,
        areas: &[SamWorkArea],
        masks: &SamMaskStore,
        mut image_digest: F,
    ) -> Result<AnnotationSnapshot, String>
    where
        F: FnMut(&SamWorkArea, &newvolim_protocol::SamRleMask) -> Result<String, String>,
    {
        if request.name.trim().is_empty() || request.selections.is_empty() {
            return Err("annotation snapshot needs a name and at least one accepted object".into());
        }
        request.label_schema.validate()?;
        let area_by_id = areas
            .iter()
            .map(|area| (area.id.as_str(), area))
            .collect::<HashMap<_, _>>();
        let mut identities = HashSet::new();
        let mut samples = Vec::with_capacity(request.selections.len());
        for selection in &request.selections {
            if !identities.insert((
                selection.work_area_id.as_str(),
                selection.result_name.as_str(),
                selection.label_id,
            )) {
                return Err("annotation snapshot contains the same accepted object twice".into());
            }
            let area = area_by_id
                .get(selection.work_area_id.as_str())
                .ok_or_else(|| {
                    format!("SAM work area {} does not exist", selection.work_area_id)
                })?;
            if area.label_schema.as_ref() != Some(&request.label_schema) {
                return Err(format!(
                    "SAM work area {} uses another label schema revision",
                    area.id
                ));
            }
            let published = area
                .published_results
                .iter()
                .rev()
                .find(|result| {
                    result.result_name == selection.result_name
                        && result.label_id == selection.label_id
                })
                .ok_or_else(|| {
                    format!(
                        "accepted object {}/{} is absent",
                        selection.result_name, selection.label_id
                    )
                })?;
            if published.final_mask_sha256.len() != 64
                || !published
                    .final_mask_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(format!(
                    "accepted object {}/{} predates final-mask digests",
                    selection.result_name, selection.label_id
                ));
            }
            let class = published.annotation_class.as_ref().ok_or_else(|| {
                format!(
                    "accepted object {}/{} has no named annotation type",
                    selection.result_name, selection.label_id
                )
            })?;
            if !request
                .label_schema
                .classes
                .iter()
                .any(|candidate| candidate == class)
            {
                return Err(format!(
                    "accepted object {}/{} uses another annotation type revision",
                    selection.result_name, selection.label_id
                ));
            }
            let sample_id = digest_strings(&[
                dataset,
                &area.id,
                &selection.result_name,
                &selection.label_id.to_string(),
                &published.final_mask_sha256,
            ]);
            let final_mask =
                masks.accepted_mask(actor, dataset, &area.id, &published.final_mask_sha256)?;
            let image_rgb_sha256 = image_digest(area, &final_mask)?;
            let (h_axis, v_axis, cut_axis) = area.plane.axes();
            let mut bounds_xyz = [0_u64; 6];
            bounds_xyz[h_axis] = u64::from(area.bounds[0]);
            bounds_xyz[v_axis] = u64::from(area.bounds[1]);
            bounds_xyz[cut_axis] = u64::from(area.z);
            bounds_xyz[h_axis + 3] = u64::from(area.bounds[2]);
            bounds_xyz[v_axis + 3] = u64::from(area.bounds[3]);
            bounds_xyz[cut_axis + 3] = u64::from(area.z) + 1;
            samples.push(AnnotationSnapshotSample {
                sample_id,
                work_area_id: area.id.clone(),
                result_name: selection.result_name.clone(),
                result_revision_id: published.final_mask_sha256.clone(),
                object_id: selection.label_id,
                class_id: class.class_id,
                class_name: class.name.clone(),
                final_mask_sha256: published.final_mask_sha256.clone(),
                image_rgb_sha256: Some(image_rgb_sha256),
                final_mask: Some(final_mask),
                prompts: Some(area.prompts.clone()),
                split: selection.split,
                bounds_xyz,
                timepoint: area.timepoint,
                image_recipe: area.image_recipe.clone(),
                model_revision_id: published.model_revision_id.clone(),
                prompt_revision: published.prompt_revision,
                correction_revision: published.correction_revision,
            });
        }
        if !samples
            .iter()
            .any(|sample| sample.split == AnnotationDataSplit::Train)
        {
            return Err("annotation snapshot has no training samples".into());
        }
        let mut snapshot = AnnotationSnapshot {
            schema_version: SCHEMA_VERSION,
            snapshot_id: String::new(),
            name: request.name.trim().to_owned(),
            dataset: dataset.into(),
            dataset_revision_id,
            label_schema: request.label_schema,
            samples,
            split_seed: request.split_seed,
            selection_query: request.selection_query,
            created_by: actor.into(),
            created_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| error.to_string())?
                .as_millis() as u64,
        };
        let canonical = serde_json::to_vec(&snapshot).map_err(|error| error.to_string())?;
        snapshot.snapshot_id = format!("sha256-{:x}", Sha256::digest(canonical));
        validate_snapshot(&snapshot)?;
        if let Some(root) = &self.root {
            let path = root.join(format!("{}.json", snapshot.snapshot_id));
            if path.exists() {
                return Err("annotation snapshot ID already exists".into());
            }
            atomic_write(
                &path,
                &serde_json::to_vec_pretty(&snapshot).map_err(|error| error.to_string())?,
            )?;
        }
        self.snapshots
            .lock()
            .map_err(|_| "annotation snapshot store is unavailable".to_owned())?
            .insert(snapshot.snapshot_id.clone(), snapshot.clone());
        Ok(snapshot)
    }

    pub fn get(&self, id: &str) -> Result<AnnotationSnapshot, String> {
        self.snapshots
            .lock()
            .map_err(|_| "annotation snapshot store is unavailable".to_owned())?
            .get(id)
            .cloned()
            .ok_or_else(|| "annotation snapshot does not exist".into())
    }

    pub fn list(
        &self,
        actor: &str,
        dataset: &str,
    ) -> Result<Vec<AnnotationSnapshotSummary>, String> {
        let mut snapshots = self
            .snapshots
            .lock()
            .map_err(|_| "annotation snapshot store is unavailable".to_owned())?
            .values()
            .filter(|snapshot| snapshot.created_by == actor && snapshot.dataset == dataset)
            .map(|snapshot| AnnotationSnapshotSummary {
                snapshot_id: snapshot.snapshot_id.clone(),
                name: snapshot.name.clone(),
                dataset: snapshot.dataset.clone(),
                schema_revision_id: snapshot.label_schema.revision_id.clone(),
                sample_count: snapshot.samples.len() as u64,
                annotation_type_names: snapshot
                    .label_schema
                    .classes
                    .iter()
                    .map(|class| class.name.clone())
                    .collect(),
                created_at_ms: snapshot.created_at_ms,
            })
            .collect::<Vec<_>>();
        snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.created_at_ms));
        Ok(snapshots)
    }
}

fn validate_snapshot(snapshot: &AnnotationSnapshot) -> Result<(), String> {
    if !matches!(snapshot.schema_version, 1 | 2 | SCHEMA_VERSION)
        || !snapshot.snapshot_id.starts_with("sha256-")
        || snapshot.name.trim().is_empty()
        || snapshot.dataset.trim().is_empty()
        || snapshot.dataset_revision_id.trim().is_empty()
        || snapshot.samples.is_empty()
    {
        return Err("invalid annotation snapshot manifest".into());
    }
    snapshot.label_schema.validate()?;
    let classes = snapshot
        .label_schema
        .classes
        .iter()
        .map(|class| (class.class_id, class.name.as_str()))
        .collect::<HashMap<_, _>>();
    for sample in &snapshot.samples {
        match classes.get(&sample.class_id) {
            Some(name) if *name == sample.class_name => {}
            Some(_) => {
                return Err(format!(
                    "annotation snapshot sample {} has a class name that differs from its schema",
                    sample.sample_id
                ));
            }
            None => {
                return Err(format!(
                    "annotation snapshot sample {} uses unknown annotation type {}",
                    sample.sample_id, sample.class_id
                ));
            }
        }
        if snapshot.schema_version >= 2 {
            let mask = sample.final_mask.as_ref().ok_or_else(|| {
                format!(
                    "annotation snapshot sample {} has no final mask artifact",
                    sample.sample_id
                )
            })?;
            if sample.prompts.is_none() {
                return Err(format!(
                    "annotation snapshot sample {} has no saved prompts",
                    sample.sample_id
                ));
            }
            if canonical_mask_digest(mask) != sample.final_mask_sha256 {
                return Err(format!(
                    "annotation snapshot sample {} mask differs from its digest",
                    sample.sample_id
                ));
            }
        }
        if snapshot.schema_version >= 3
            && sample.image_rgb_sha256.as_ref().is_none_or(|digest| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            return Err(format!(
                "annotation snapshot sample {} has no valid image crop digest",
                sample.sample_id
            ));
        }
    }
    Ok(())
}

fn canonical_mask_digest(mask: &newvolim_protocol::SamRleMask) -> String {
    let mut digest = Sha256::new();
    digest.update(b"rozt.final-binary-mask/v1\0");
    digest.update(mask.width.to_le_bytes());
    digest.update(mask.height.to_le_bytes());
    for value in mask.origin_xy.into_iter().chain(mask.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    for run in &mask.runs {
        digest.update(run.to_le_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn digest_strings(values: &[&str]) -> String {
    let mut digest = Sha256::new();
    for value in values {
        digest.update((value.len() as u64).to_le_bytes());
        digest.update(value.as_bytes());
    }
    format!("sha256-{:x}", digest.finalize())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    fs::rename(&temporary, path).map_err(|error| error.to_string())
}
