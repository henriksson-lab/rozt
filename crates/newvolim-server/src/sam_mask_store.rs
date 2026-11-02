//! Durable SAM work areas and bounded, identity-scoped sparse tri-state masks.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use newvolim_protocol::{
    encode_sam_preview_binary, AnnotationClassSchema, OrthogonalPlane, SamMaskPatch,
    SamMaskSessionRef, SamMaskSessionState, SamMaskTileDescriptor, SamMaskTilePlanes,
    SamPreviewResponse, SamPromptSet, SamRleMask, SamWorkArea, SamWorkAreaCreate,
    SamWorkAreaImageRecipe, SamWorkAreaPreviewState, SamWorkAreaPublishedResult, SamWorkAreaUpdate,
    SAM_MASK_TILE_SIDE,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const SCHEMA_VERSION: u32 = 1;
const MAX_SESSIONS: usize = 64;
const MAX_TILES_PER_SESSION: usize = 2_048;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SamMutationErrorKind {
    Invalid,
    Conflict,
}

#[derive(Debug)]
pub(crate) struct SamMutationError {
    kind: SamMutationErrorKind,
    message: String,
}

impl SamMutationError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: SamMutationErrorKind::Invalid,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: SamMutationErrorKind::Conflict,
            message: message.into(),
        }
    }

    pub(crate) fn kind(&self) -> SamMutationErrorKind {
        self.kind
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

#[derive(Clone)]
pub struct SamMaskStore {
    inner: Arc<Mutex<Store>>,
    root: Option<Arc<PathBuf>>,
    index: Option<Arc<Mutex<Connection>>>,
}

impl Default for SamMaskStore {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Store::default())),
            root: None,
            index: None,
        }
    }
}

#[derive(Default)]
struct Store {
    sessions: HashMap<String, Session>,
}

#[derive(Clone)]
struct Session {
    owner: String,
    dataset: String,
    revision: u64,
    z: u32,
    tiles: HashMap<(u32, u32), Tile>,
    accepted_masks: HashMap<String, SamRleMask>,
    area: Option<Area>,
}

#[derive(Clone)]
struct Area {
    revision: u64,
    name: String,
    timepoint: u32,
    plane: OrthogonalPlane,
    bounds: [u32; 4],
    image_recipe: SamWorkAreaImageRecipe,
    prompts: SamPromptSet,
    model_revision_id: Option<String>,
    label_schema: Option<AnnotationClassSchema>,
    active_class_id: Option<u32>,
    preview: Option<SamWorkAreaPreviewState>,
    published_results: Vec<SamWorkAreaPublishedResult>,
}

#[derive(Clone)]
struct Tile {
    width: u32,
    height: u32,
    planes: SamMaskTilePlanes,
    file: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    id: String,
    owner: String,
    dataset: String,
    mask_revision: u64,
    z: u32,
    area_revision: u64,
    name: String,
    timepoint: u32,
    #[serde(default)]
    plane: OrthogonalPlane,
    bounds: [u32; 4],
    image_recipe: SamWorkAreaImageRecipe,
    prompts: SamPromptSet,
    #[serde(default)]
    model_revision_id: Option<String>,
    #[serde(default)]
    label_schema: Option<AnnotationClassSchema>,
    #[serde(default)]
    active_class_id: Option<u32>,
    preview: Option<SamWorkAreaPreviewState>,
    #[serde(default)]
    published_results: Vec<SamWorkAreaPublishedResult>,
    tiles: Vec<ManifestTile>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManifestTile {
    tile_x: u32,
    tile_y: u32,
    width: u32,
    height: u32,
    file: String,
}

impl SamMaskStore {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root)
            .map_err(|error| format!("create SAM work-area directory: {error}"))?;
        let index =
            Connection::open(root.join("index.sqlite3")).map_err(|error| error.to_string())?;
        index
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE IF NOT EXISTS work_areas (
                   id TEXT PRIMARY KEY,
                   owner TEXT NOT NULL,
                   dataset TEXT NOT NULL,
                   name TEXT NOT NULL,
                   z INTEGER NOT NULL,
                   timepoint INTEGER NOT NULL,
                   revision INTEGER NOT NULL,
                   x0 INTEGER NOT NULL,
                   y0 INTEGER NOT NULL,
                   x1 INTEGER NOT NULL,
                   y1 INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS work_areas_owner_dataset
                   ON work_areas(owner, dataset, name);",
            )
            .map_err(|error| error.to_string())?;
        let mut store = Store::default();
        for entry in fs::read_dir(&root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                continue;
            }
            let manifest_path = entry.path().join("manifest.json");
            if !manifest_path.is_file() {
                continue;
            }
            let manifest: Manifest = serde_json::from_slice(
                &fs::read(&manifest_path).map_err(|error| error.to_string())?,
            )
            .map_err(|error| format!("read {}: {error}", manifest_path.display()))?;
            if manifest.schema_version != SCHEMA_VERSION
                || manifest.id != entry.file_name().to_string_lossy()
            {
                return Err(format!(
                    "invalid SAM work-area manifest {}",
                    manifest_path.display()
                ));
            }
            let mut tiles = HashMap::new();
            for tile in &manifest.tiles {
                let descriptor = SamMaskTileDescriptor {
                    tile_x: tile.tile_x,
                    tile_y: tile.tile_y,
                    width: tile.width,
                    height: tile.height,
                };
                let plane_bytes = tile_plane_bytes(&descriptor)?;
                let path = entry.path().join("mask").join(&tile.file);
                let bytes =
                    fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
                if bytes.len() != plane_bytes.saturating_mul(2) {
                    return Err(format!(
                        "SAM mask tile {} has the wrong length",
                        path.display()
                    ));
                }
                tiles.insert(
                    (tile.tile_x, tile.tile_y),
                    Tile {
                        width: tile.width,
                        height: tile.height,
                        planes: SamMaskTilePlanes {
                            foreground: bytes[..plane_bytes].to_vec(),
                            background: bytes[plane_bytes..].to_vec(),
                        },
                        file: Some(tile.file.clone()),
                    },
                );
            }
            let id = manifest.id.clone();
            let mut accepted_masks = HashMap::new();
            let accepted_directory = entry.path().join("accepted");
            if accepted_directory.is_dir() {
                for mask_entry in
                    fs::read_dir(&accepted_directory).map_err(|error| error.to_string())?
                {
                    let mask_entry = mask_entry.map_err(|error| error.to_string())?;
                    if mask_entry
                        .path()
                        .extension()
                        .and_then(|value| value.to_str())
                        != Some("json")
                    {
                        continue;
                    }
                    let digest = mask_entry
                        .path()
                        .file_stem()
                        .and_then(|value| value.to_str())
                        .ok_or("accepted SAM mask has an invalid filename")?
                        .to_owned();
                    let mask = serde_json::from_slice(
                        &fs::read(mask_entry.path()).map_err(|error| error.to_string())?,
                    )
                    .map_err(|error| format!("read accepted SAM mask {digest}: {error}"))?;
                    accepted_masks.insert(digest, mask);
                }
            }
            store.sessions.insert(
                id.clone(),
                Session {
                    owner: manifest.owner,
                    dataset: manifest.dataset,
                    revision: manifest.mask_revision,
                    z: manifest.z,
                    tiles,
                    accepted_masks,
                    area: Some(Area {
                        revision: manifest.area_revision,
                        name: manifest.name,
                        timepoint: manifest.timepoint,
                        plane: manifest.plane,
                        bounds: manifest.bounds,
                        image_recipe: manifest.image_recipe,
                        prompts: manifest.prompts,
                        model_revision_id: manifest.model_revision_id,
                        label_schema: manifest.label_schema,
                        active_class_id: manifest.active_class_id,
                        preview: manifest.preview,
                        published_results: manifest.published_results,
                    }),
                },
            );
            upsert_index(&index, store.sessions.get(&id).unwrap(), &id)?;
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(store)),
            root: Some(Arc::new(root)),
            index: Some(Arc::new(Mutex::new(index))),
        })
    }

    pub fn create(
        &self,
        owner: String,
        dataset: String,
        z: u32,
    ) -> Result<SamMaskSessionState, String> {
        let mut store = self.lock()?;
        ensure_capacity(&store)?;
        let id = Uuid::new_v4().to_string();
        store.sessions.insert(
            id.clone(),
            Session {
                owner,
                dataset,
                revision: 0,
                z,
                tiles: HashMap::new(),
                accepted_masks: HashMap::new(),
                area: None,
            },
        );
        Ok(state(&id, store.sessions.get(&id).unwrap()))
    }

    pub fn list_work_areas(&self, owner: &str, dataset: &str) -> Result<Vec<SamWorkArea>, String> {
        let store = self.lock()?;
        let mut areas = store
            .sessions
            .iter()
            .filter(|(_, session)| session.owner == owner && session.dataset == dataset)
            .filter_map(|(id, session)| work_area(id, session))
            .collect::<Vec<_>>();
        areas.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
        Ok(areas)
    }

    pub fn create_work_area(
        &self,
        owner: String,
        dataset: String,
        request: SamWorkAreaCreate,
    ) -> Result<SamWorkArea, String> {
        validate_area_create(&request)?;
        let mut store = self.lock()?;
        ensure_capacity(&store)?;
        let id = Uuid::new_v4().to_string();
        let session = Session {
            owner,
            dataset,
            revision: 0,
            z: request.z,
            tiles: HashMap::new(),
            accepted_masks: HashMap::new(),
            area: Some(Area {
                revision: 0,
                name: request.name.trim().to_owned(),
                timepoint: request.timepoint,
                plane: request.plane,
                bounds: request.bounds,
                image_recipe: request.image_recipe,
                prompts: SamPromptSet {
                    revision: 0,
                    z: request.z,
                    points: Vec::new(),
                    boxes: Vec::new(),
                    mask_strokes: Vec::new(),
                    mask_session: Some(SamMaskSessionRef {
                        id: id.clone(),
                        revision: 0,
                    }),
                },
                model_revision_id: request.model_revision_id,
                label_schema: request.label_schema,
                active_class_id: request.active_class_id,
                preview: None,
                published_results: Vec::new(),
            }),
        };
        self.persist(&id, &session)?;
        let result = work_area(&id, &session).unwrap();
        store.sessions.insert(id, session);
        Ok(result)
    }

    pub fn update_work_area(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        request: SamWorkAreaUpdate,
    ) -> Result<SamWorkArea, SamMutationError> {
        let mut store = self.lock().map_err(SamMutationError::invalid)?;
        let current = owned_session(&store.sessions, owner, dataset, id)
            .map_err(SamMutationError::invalid)?;
        let mut candidate = current.clone();
        let area = candidate
            .area
            .as_mut()
            .ok_or_else(|| SamMutationError::invalid("SAM work area does not exist"))?;
        if request.expected_revision != area.revision {
            return Err(SamMutationError::conflict(format!(
                "SAM work-area revision changed: expected {}, current {}",
                request.expected_revision, area.revision
            )));
        }
        if request.name.trim().is_empty() {
            return Err(SamMutationError::invalid("SAM work-area name is empty"));
        }
        validate_prompts(&request.prompts, candidate.z, area.bounds)
            .map_err(SamMutationError::invalid)?;
        let expected_mask = SamMaskSessionRef {
            id: id.into(),
            revision: candidate.revision,
        };
        if request.prompts.mask_session.as_ref() != Some(&expected_mask) {
            return Err(SamMutationError::invalid(
                "SAM work-area prompts refer to a different mask revision",
            ));
        }
        area.name = request.name.trim().to_owned();
        area.image_recipe = request.image_recipe;
        area.prompts = request.prompts;
        validate_class_selection(request.label_schema.as_ref(), request.active_class_id)
            .map_err(SamMutationError::invalid)?;
        area.model_revision_id = request.model_revision_id;
        area.label_schema = request.label_schema;
        area.active_class_id = request.active_class_id;
        area.preview = None;
        area.revision = area
            .revision
            .checked_add(1)
            .ok_or_else(|| SamMutationError::invalid("SAM work-area revision overflow"))?;
        self.persist(id, &candidate)
            .map_err(SamMutationError::invalid)?;
        let result = work_area(id, &candidate).unwrap();
        store.sessions.insert(id.into(), candidate);
        Ok(result)
    }

    pub fn work_area(&self, owner: &str, dataset: &str, id: &str) -> Result<SamWorkArea, String> {
        let store = self.lock()?;
        work_area(id, owned_session(&store.sessions, owner, dataset, id)?)
            .ok_or_else(|| "SAM work area does not exist".into())
    }

    pub fn delete_work_area(&self, owner: &str, dataset: &str, id: &str) -> Result<(), String> {
        let mut store = self.lock()?;
        let session = owned_session(&store.sessions, owner, dataset, id)?;
        if session.area.is_none() {
            return Err("SAM work area does not exist".into());
        }
        if let Some(root) = &self.root {
            let directory = root.join(id);
            if directory.exists() {
                fs::remove_dir_all(&directory)
                    .map_err(|error| format!("delete {}: {error}", directory.display()))?;
            }
        }
        if let Some(index) = &self.index {
            index
                .lock()
                .map_err(|_| "SAM work-area index is unavailable".to_owned())?
                .execute("DELETE FROM work_areas WHERE id = ?1", params![id])
                .map_err(|error| error.to_string())?;
        }
        store.sessions.remove(id);
        Ok(())
    }

    pub fn clear_work_area(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
    ) -> Result<SamWorkArea, String> {
        let mut store = self.lock()?;
        let current = owned_session(&store.sessions, owner, dataset, id)?;
        let mut candidate = current.clone();
        candidate.revision = candidate
            .revision
            .checked_add(1)
            .ok_or("SAM mask revision overflow")?;
        candidate.tiles.clear();
        let area = candidate
            .area
            .as_mut()
            .ok_or("SAM work area does not exist")?;
        area.revision = area
            .revision
            .checked_add(1)
            .ok_or("SAM work-area revision overflow")?;
        area.prompts.revision = area.prompts.revision.wrapping_add(1);
        area.prompts.points.clear();
        area.prompts.boxes.clear();
        area.prompts.mask_strokes.clear();
        area.prompts.mask_session = Some(SamMaskSessionRef {
            id: id.into(),
            revision: candidate.revision,
        });
        area.preview = None;
        self.persist(id, &candidate)?;
        let result = work_area(id, &candidate).unwrap();
        store.sessions.insert(id.into(), candidate);
        Ok(result)
    }

    pub fn record_preview(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        model_revision_id: Option<String>,
        preview: &SamPreviewResponse,
    ) -> Result<(), String> {
        let mut store = self.lock()?;
        let current = owned_session(&store.sessions, owner, dataset, id)?;
        let mut candidate = current.clone();
        let area = candidate
            .area
            .as_mut()
            .ok_or("SAM work area does not exist")?;
        if preview.prompt_revision != area.prompts.revision
            || preview.image_recipe_revision != area.image_recipe.revision
        {
            return Err("SAM preview does not match its work area".into());
        }
        if area.model_revision_id != model_revision_id {
            return Err("SAM preview model does not match its work area".into());
        }
        area.preview = Some(SamWorkAreaPreviewState {
            prompt_revision: preview.prompt_revision,
            image_recipe_revision: preview.image_recipe_revision,
            predictor: preview.predictor.clone(),
            selected_candidate: preview.selected_candidate,
            selected_score: preview
                .candidates
                .iter()
                .find(|candidate| candidate.candidate == preview.selected_candidate)
                .map(|candidate| candidate.score),
            model_revision_id,
        });
        if let Some(root) = &self.root {
            atomic_write(
                &root.join(id).join("preview.bin"),
                &encode_sam_preview_binary(preview)?,
            )?;
        }
        self.persist(id, &candidate)?;
        store.sessions.insert(id.into(), candidate);
        Ok(())
    }

    pub fn record_publication(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        published: SamWorkAreaPublishedResult,
        final_mask: &SamRleMask,
    ) -> Result<(), String> {
        let mut store = self.lock()?;
        let current = owned_session(&store.sessions, owner, dataset, id)?;
        let mut candidate = current.clone();
        if published.final_mask_sha256.is_empty() {
            return Err("accepted SAM mask has no content digest".into());
        }
        if canonical_mask_digest(final_mask) != published.final_mask_sha256 {
            return Err("accepted SAM mask differs from its content digest".into());
        }
        candidate
            .accepted_masks
            .insert(published.final_mask_sha256.clone(), final_mask.clone());
        if let Some(root) = &self.root {
            let directory = root.join(id).join("accepted");
            fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            atomic_write(
                &directory.join(format!("{}.json", published.final_mask_sha256)),
                &serde_json::to_vec(final_mask).map_err(|error| error.to_string())?,
            )?;
        }
        candidate
            .area
            .as_mut()
            .ok_or("SAM work area does not exist")?
            .published_results
            .push(published);
        self.persist(id, &candidate)?;
        store.sessions.insert(id.into(), candidate);
        Ok(())
    }

    pub fn accepted_mask(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        digest: &str,
    ) -> Result<SamRleMask, String> {
        let store = self.lock()?;
        let session = owned_session(&store.sessions, owner, dataset, id)?;
        let published = session
            .area
            .as_ref()
            .ok_or("SAM work area does not exist")?
            .published_results
            .iter()
            .any(|result| result.final_mask_sha256 == digest);
        if !published {
            return Err("accepted mask is not published by this work area".into());
        }
        session
            .accepted_masks
            .get(digest)
            .cloned()
            .ok_or_else(|| "accepted object predates stored final-mask artifacts".into())
    }

    pub fn preview(&self, owner: &str, dataset: &str, id: &str) -> Result<Vec<u8>, String> {
        let store = self.lock()?;
        let session = owned_session(&store.sessions, owner, dataset, id)?;
        if session
            .area
            .as_ref()
            .and_then(|area| area.preview.as_ref())
            .is_none()
        {
            return Err("SAM work area has no saved preview".into());
        }
        let root = self
            .root
            .as_ref()
            .ok_or("SAM work-area persistence is disabled")?;
        fs::read(root.join(id).join("preview.bin")).map_err(|error| error.to_string())
    }

    pub fn patch(
        &self,
        owner: &str,
        dataset: &str,
        id: &str,
        patch: SamMaskPatch,
    ) -> Result<SamMaskSessionState, SamMutationError> {
        let mut store = self.lock().map_err(SamMutationError::invalid)?;
        let current = owned_session(&store.sessions, owner, dataset, id)
            .map_err(SamMutationError::invalid)?;
        let mut candidate = current.clone();
        if patch.header.expected_revision != candidate.revision {
            return Err(SamMutationError::conflict(format!(
                "SAM mask revision changed: expected {}, current {}",
                patch.header.expected_revision, candidate.revision
            )));
        }
        if patch.header.z != candidate.z || patch.header.tile_size != SAM_MASK_TILE_SIDE {
            return Err(SamMutationError::invalid(
                "SAM mask patch plane or tile size differs from its session",
            ));
        }
        let new_keys = patch
            .header
            .tiles
            .iter()
            .filter(|tile| !candidate.tiles.contains_key(&(tile.tile_x, tile.tile_y)))
            .count();
        if candidate.tiles.len().saturating_add(new_keys) > MAX_TILES_PER_SESSION {
            return Err(SamMutationError::invalid(
                "SAM mask session exceeds its tile limit",
            ));
        }
        let next_revision = candidate
            .revision
            .checked_add(1)
            .ok_or_else(|| SamMutationError::invalid("SAM mask revision overflow"))?;
        for (descriptor, planes) in patch.header.tiles.into_iter().zip(patch.planes) {
            let key = (descriptor.tile_x, descriptor.tile_y);
            if planes.foreground.iter().all(|byte| *byte == 0)
                && planes.background.iter().all(|byte| *byte == 0)
            {
                candidate.tiles.remove(&key);
            } else {
                candidate.tiles.insert(
                    key,
                    Tile {
                        width: descriptor.width,
                        height: descriptor.height,
                        planes,
                        file: candidate.area.as_ref().map(|_| {
                            format!(
                                "{}-{}-r{next_revision}.mask",
                                descriptor.tile_x, descriptor.tile_y
                            )
                        }),
                    },
                );
            }
        }
        candidate.revision = next_revision;
        if let Some(area) = &mut candidate.area {
            area.prompts.mask_session = Some(SamMaskSessionRef {
                id: id.into(),
                revision: next_revision,
            });
            area.preview = None;
        }
        self.persist(id, &candidate)
            .map_err(SamMutationError::invalid)?;
        let result = state(id, &candidate);
        store.sessions.insert(id.into(), candidate);
        Ok(result)
    }

    pub fn delete(&self, owner: &str, dataset: &str, id: &str) -> Result<(), String> {
        let mut store = self.lock()?;
        let session = owned_session(&store.sessions, owner, dataset, id)?;
        if session.area.is_some() {
            return Err("SAM mask belongs to a durable work area".into());
        }
        store.sessions.remove(id);
        Ok(())
    }

    pub fn bounds(
        &self,
        owner: &str,
        dataset: &str,
        reference: &SamMaskSessionRef,
        z: u32,
    ) -> Result<Option<[f64; 4]>, String> {
        let store = self.lock()?;
        let session = owned_session(&store.sessions, owner, dataset, &reference.id)?;
        verify_reference(session, reference, z)?;
        let mut bounds: Option<[u64; 4]> = None;
        for (&(tile_x, tile_y), tile) in &session.tiles {
            for index in 0..u64::from(tile.width) * u64::from(tile.height) {
                if !bit(&tile.planes.foreground, index) && !bit(&tile.planes.background, index) {
                    continue;
                }
                let local_x = index % u64::from(tile.width);
                let local_y = index / u64::from(tile.width);
                let x = u64::from(tile_x) * u64::from(SAM_MASK_TILE_SIDE) + local_x;
                let y = u64::from(tile_y) * u64::from(SAM_MASK_TILE_SIDE) + local_y;
                if let Some(bounds) = &mut bounds {
                    bounds[0] = bounds[0].min(x);
                    bounds[1] = bounds[1].min(y);
                    bounds[2] = bounds[2].max(x + 1);
                    bounds[3] = bounds[3].max(y + 1);
                } else {
                    bounds = Some([x, y, x + 1, y + 1]);
                }
            }
        }
        Ok(bounds.map(|bounds| bounds.map(|value| value as f64)))
    }

    pub fn logits(
        &self,
        owner: &str,
        dataset: &str,
        reference: &SamMaskSessionRef,
        z: u32,
        crop_origin: [f64; 2],
        crop_extent: [f64; 2],
    ) -> Result<Vec<f32>, String> {
        const SIDE: usize = 256;
        let store = self.lock()?;
        let session = owned_session(&store.sessions, owner, dataset, &reference.id)?;
        verify_reference(session, reference, z)?;
        let mut logits = vec![0.0; SIDE * SIDE];
        for out_y in 0..SIDE {
            for out_x in 0..SIDE {
                let x = crop_origin[0] + (out_x as f64 + 0.5) * crop_extent[0] / SIDE as f64;
                let y = crop_origin[1] + (out_y as f64 + 0.5) * crop_extent[1] / SIDE as f64;
                if x < 0.0 || y < 0.0 {
                    continue;
                }
                let x = x.floor() as u64;
                let y = y.floor() as u64;
                let tile_x = (x / u64::from(SAM_MASK_TILE_SIDE)) as u32;
                let tile_y = (y / u64::from(SAM_MASK_TILE_SIDE)) as u32;
                let Some(tile) = session.tiles.get(&(tile_x, tile_y)) else {
                    continue;
                };
                let local_x = x % u64::from(SAM_MASK_TILE_SIDE);
                let local_y = y % u64::from(SAM_MASK_TILE_SIDE);
                if local_x >= u64::from(tile.width) || local_y >= u64::from(tile.height) {
                    continue;
                }
                let index = local_y * u64::from(tile.width) + local_x;
                logits[out_y * SIDE + out_x] = if bit(&tile.planes.foreground, index) {
                    8.0
                } else if bit(&tile.planes.background, index) {
                    -8.0
                } else {
                    0.0
                };
            }
        }
        Ok(logits)
    }

    fn persist(&self, id: &str, session: &Session) -> Result<(), String> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let Some(area) = &session.area else {
            return Ok(());
        };
        let directory = root.join(id);
        let mask_directory = directory.join("mask");
        fs::create_dir_all(&mask_directory).map_err(|error| error.to_string())?;
        let mut manifest_tiles = Vec::with_capacity(session.tiles.len());
        for (&(tile_x, tile_y), tile) in &session.tiles {
            let file = tile
                .file
                .clone()
                .ok_or("durable SAM tile has no file name")?;
            let path = mask_directory.join(&file);
            if !path.exists() {
                let mut bytes =
                    Vec::with_capacity(tile.planes.foreground.len() + tile.planes.background.len());
                bytes.extend_from_slice(&tile.planes.foreground);
                bytes.extend_from_slice(&tile.planes.background);
                atomic_write(&path, &bytes)?;
            }
            manifest_tiles.push(ManifestTile {
                tile_x,
                tile_y,
                width: tile.width,
                height: tile.height,
                file,
            });
        }
        manifest_tiles.sort_by_key(|tile| (tile.tile_y, tile.tile_x));
        let manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            id: id.into(),
            owner: session.owner.clone(),
            dataset: session.dataset.clone(),
            mask_revision: session.revision,
            z: session.z,
            area_revision: area.revision,
            name: area.name.clone(),
            timepoint: area.timepoint,
            plane: area.plane,
            bounds: area.bounds,
            image_recipe: area.image_recipe.clone(),
            prompts: area.prompts.clone(),
            model_revision_id: area.model_revision_id.clone(),
            label_schema: area.label_schema.clone(),
            active_class_id: area.active_class_id,
            preview: area.preview.clone(),
            published_results: area.published_results.clone(),
            tiles: manifest_tiles,
        };
        atomic_write(
            &directory.join("manifest.json"),
            &serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?,
        )?;
        if let Some(index) = &self.index {
            let index = index
                .lock()
                .map_err(|_| "SAM work-area index is unavailable".to_owned())?;
            upsert_index(&index, session, id)?;
        }
        let retained = manifest
            .tiles
            .into_iter()
            .map(|tile| tile.file)
            .collect::<HashSet<_>>();
        for entry in fs::read_dir(&mask_directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !retained.contains(&name) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Store>, String> {
        self.inner
            .lock()
            .map_err(|_| "SAM mask store is unavailable".into())
    }
}

fn upsert_index(index: &Connection, session: &Session, id: &str) -> Result<(), String> {
    let Some(area) = &session.area else {
        return Ok(());
    };
    index
        .execute(
            "INSERT INTO work_areas(id,owner,dataset,name,z,timepoint,revision,x0,y0,x1,y1)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO UPDATE SET owner=excluded.owner,dataset=excluded.dataset,
               name=excluded.name,z=excluded.z,timepoint=excluded.timepoint,
               revision=excluded.revision,x0=excluded.x0,y0=excluded.y0,x1=excluded.x1,y1=excluded.y1",
            params![
                id,
                &session.owner,
                &session.dataset,
                &area.name,
                session.z,
                area.timepoint,
                area.revision,
                area.bounds[0],
                area.bounds[1],
                area.bounds[2],
                area.bounds[3]
            ],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn ensure_capacity(store: &Store) -> Result<(), String> {
    if store.sessions.len() >= MAX_SESSIONS {
        Err("too many active SAM mask sessions".into())
    } else {
        Ok(())
    }
}

fn validate_area_create(request: &SamWorkAreaCreate) -> Result<(), String> {
    if request.name.trim().is_empty() {
        return Err("SAM work-area name is empty".into());
    }
    let [x0, y0, x1, y1] = request.bounds;
    if x0 >= x1 || y0 >= y1 {
        return Err("SAM work-area bounds are empty".into());
    }
    validate_class_selection(request.label_schema.as_ref(), request.active_class_id)?;
    Ok(())
}

fn validate_class_selection(
    schema: Option<&AnnotationClassSchema>,
    active_class_id: Option<u32>,
) -> Result<(), String> {
    if let Some(schema) = schema {
        schema.validate()?;
    }
    match (schema, active_class_id) {
        (Some(schema), Some(class_id))
            if schema
                .classes
                .iter()
                .any(|class| class.class_id == class_id) =>
        {
            Ok(())
        }
        (None, None) => Ok(()),
        (Some(_), None) => Err("SAM work area has annotation types but no active type".into()),
        _ => Err("SAM active annotation type is absent from its schema".into()),
    }
}

fn validate_prompts(prompts: &SamPromptSet, z: u32, bounds: [u32; 4]) -> Result<(), String> {
    if prompts.z != z {
        return Err("SAM prompts belong to another z plane".into());
    }
    let inside = |point: [f64; 2]| {
        point[0] >= f64::from(bounds[0])
            && point[1] >= f64::from(bounds[1])
            && point[0] < f64::from(bounds[2])
            && point[1] < f64::from(bounds[3])
    };
    if prompts.points.iter().any(|point| !inside(point.xy))
        || prompts.boxes.iter().any(|item| {
            !inside(item.min_xy)
                || item.max_xy[0] > f64::from(bounds[2])
                || item.max_xy[1] > f64::from(bounds[3])
        })
        || prompts
            .mask_strokes
            .iter()
            .flat_map(|stroke| &stroke.points)
            .any(|point| !inside(*point))
    {
        return Err("SAM prompt lies outside its work area".into());
    }
    Ok(())
}

fn work_area(id: &str, session: &Session) -> Option<SamWorkArea> {
    let area = session.area.as_ref()?;
    Some(SamWorkArea {
        id: id.into(),
        revision: area.revision,
        name: area.name.clone(),
        timepoint: area.timepoint,
        plane: area.plane,
        z: session.z,
        bounds: area.bounds,
        image_recipe: area.image_recipe.clone(),
        prompts: area.prompts.clone(),
        mask: state(id, session),
        model_revision_id: area.model_revision_id.clone(),
        label_schema: area.label_schema.clone(),
        active_class_id: area.active_class_id,
        preview: area.preview.clone(),
        published_results: area.published_results.clone(),
    })
}

fn state(id: &str, session: &Session) -> SamMaskSessionState {
    SamMaskSessionState {
        id: id.into(),
        revision: session.revision,
        z: session.z,
        tile_size: SAM_MASK_TILE_SIDE,
        tile_count: session.tiles.len().try_into().unwrap_or(u32::MAX),
    }
}

fn owned_session<'a>(
    sessions: &'a HashMap<String, Session>,
    owner: &str,
    dataset: &str,
    id: &str,
) -> Result<&'a Session, String> {
    sessions
        .get(id)
        .filter(|session| session.owner == owner && session.dataset == dataset)
        .ok_or_else(|| "SAM mask session does not exist".into())
}

fn verify_reference(
    session: &Session,
    reference: &SamMaskSessionRef,
    z: u32,
) -> Result<(), String> {
    if session.revision != reference.revision {
        return Err(format!(
            "SAM mask revision changed: expected {}, current {}",
            reference.revision, session.revision
        ));
    }
    if session.z != z {
        return Err("SAM mask session belongs to another z plane".into());
    }
    Ok(())
}

fn bit(plane: &[u8], index: u64) -> bool {
    usize::try_from(index / 8)
        .ok()
        .and_then(|byte| plane.get(byte))
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

fn tile_plane_bytes(tile: &SamMaskTileDescriptor) -> Result<usize, String> {
    u64::from(tile.width)
        .checked_mul(u64::from(tile.height))
        .and_then(|bits| bits.checked_add(7))
        .map(|bits| bits / 8)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| "SAM mask tile dimensions overflow".into())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("SAM state path has no parent")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        Uuid::new_v4()
    ));
    fs::write(&temporary, bytes)
        .map_err(|error| format!("write {}: {error}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|error| format!("publish {}: {error}", path.display()))
}

fn canonical_mask_digest(mask: &SamRleMask) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::SamMaskPatchHeader;

    #[test]
    fn durable_work_area_round_trips_tri_state_tiles() {
        let root = tempfile::tempdir().unwrap();
        let store = SamMaskStore::open(root.path().into()).unwrap();
        let area = store
            .create_work_area(
                "alice".into(),
                "cells".into(),
                SamWorkAreaCreate {
                    plane: OrthogonalPlane::Xy,
                    name: "Area 1".into(),
                    timepoint: 0,
                    z: 3,
                    bounds: [256, 512, 512, 768],
                    image_recipe: SamWorkAreaImageRecipe {
                        revision: 7,
                        channels: Vec::new(),
                    },
                    model_revision_id: None,
                    label_schema: None,
                    active_class_id: None,
                },
            )
            .unwrap();
        let state = store
            .patch(
                "alice",
                "cells",
                &area.id,
                SamMaskPatch {
                    header: SamMaskPatchHeader {
                        expected_revision: 0,
                        z: 3,
                        tile_size: SAM_MASK_TILE_SIDE,
                        tiles: vec![SamMaskTileDescriptor {
                            tile_x: 1,
                            tile_y: 2,
                            width: 2,
                            height: 1,
                        }],
                    },
                    planes: vec![SamMaskTilePlanes {
                        foreground: vec![0b01],
                        background: vec![0b10],
                    }],
                },
            )
            .unwrap();
        assert_eq!(state.revision, 1);
        drop(store);
        let reopened = SamMaskStore::open(root.path().into()).unwrap();
        let listed = reopened.list_work_areas("alice", "cells").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].mask.tile_count, 1);
        assert_eq!(
            reopened
                .bounds(
                    "alice",
                    "cells",
                    &SamMaskSessionRef {
                        id: area.id,
                        revision: 1,
                    },
                    3,
                )
                .unwrap(),
            Some([256.0, 512.0, 258.0, 513.0])
        );
    }
}
