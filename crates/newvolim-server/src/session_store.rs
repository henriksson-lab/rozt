use crate::dataset_revision::zarr_metadata_revision;
use crate::image_placement::validated_image_placement;
use crate::render::context::current_view_scope;
use crate::scene_projection::scene_settings;
use crate::{dataset_identity, dataset_version_store::DatasetVersionStore, physical_object_store};
use newvolim_portable::{
    render::transfer::ChannelStateInputExt,
    session::{DatasetPixels, LayerChannelSummary, LocalSession, PortableRendererContext},
};
use newvolim_protocol::{
    ChannelStateInput, DatasetVersion, ImageInstanceDisplayStateRequest, SceneSettings,
};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Portable-renderer sessions keyed by configured dataset name.
pub(super) struct SessionStore {
    pub(super) view_scope: Option<newvolim_protocol::ViewSessionId>,
    pub(super) sessions: Arc<Mutex<HashMap<String, LocalSession>>>,
    session_lru: Arc<Mutex<VecDeque<String>>>,
    publication_gates: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    pub(super) revisions: Arc<Mutex<HashMap<String, String>>>,
    pub(super) dataset_versions: DatasetVersionStore,
    pub(super) pixels: DatasetPixels,
    pub(super) portable_renderer: PortableRendererContext,
    pub(super) physical_objects: physical_object_store::PhysicalObjectStore,
}

/// Read-only scientific publication identity used by feature discovery and offline jobs.
///
/// Keeping the session/cache owner private behind this projection prevents consumers that only
/// need revision validation from opening sessions, mutating publication versions, or sharing a
/// hidden process-global fallback.
#[derive(Clone)]
pub(super) struct DatasetRevisionReader {
    sessions: SessionStore,
}

impl DatasetRevisionReader {
    pub(super) fn new(sessions: SessionStore) -> Self {
        Self { sessions }
    }

    pub(super) fn revision_for(&self, dataset: &str, root: &Path) -> Result<String, String> {
        self.sessions.revision_for(dataset, root)
    }
}

/// Read-only scientific session acquisition used by offline render jobs.
///
/// This projection exposes immutable source authority and portable read sessions without granting
/// publication mutation, eviction, cache configuration, or direct version-store access.
#[derive(Clone)]
pub(super) struct ScientificSessionProvider {
    sessions: SessionStore,
}

impl ScientificSessionProvider {
    pub(super) fn new(sessions: SessionStore) -> Self {
        Self { sessions }
    }

    pub(super) fn revisions(&self) -> DatasetRevisionReader {
        DatasetRevisionReader::new(self.sessions.clone())
    }

    pub(super) fn revision_for(&self, dataset: &str, root: &Path) -> Result<String, String> {
        self.sessions.revision_for(dataset, root)
    }

    pub(super) fn source_authority(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<(newvolim_protocol::PinnedDatasetVersion, String), String> {
        self.sessions.source_authority(dataset, root)
    }

    pub(super) fn session_for(&self, dataset: &str, root: &Path) -> Result<LocalSession, String> {
        self.sessions.session_for(dataset, root)
    }
}

impl Clone for SessionStore {
    fn clone(&self) -> Self {
        Self {
            view_scope: self.view_scope.clone().or_else(current_view_scope),
            sessions: self.sessions.clone(),
            session_lru: self.session_lru.clone(),
            publication_gates: self.publication_gates.clone(),
            revisions: self.revisions.clone(),
            dataset_versions: self.dataset_versions.clone(),
            pixels: self.pixels.clone(),
            portable_renderer: self.portable_renderer.clone(),
            physical_objects: self.physical_objects.clone(),
        }
    }
}

impl SessionStore {
    const MAX_RECIPES: usize = 256;

    /// A dataset publication and every recipe installed for it share this gate. Expensive opens
    /// for unrelated datasets remain concurrent, while an old publication can no longer finish
    /// opening after eviction and re-enter the registry.
    pub(super) fn publication_gate(&self, dataset: &str) -> Result<Arc<Mutex<()>>, String> {
        let mut gates = self
            .publication_gates
            .lock()
            .map_err(|_| "dataset publication-gate registry lock was poisoned".to_owned())?;
        Ok(gates
            .entry(dataset.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone())
    }

    pub(super) fn session_key(&self, dataset: &str) -> String {
        match self.view_scope.clone().or_else(current_view_scope) {
            Some(scope) => format!("{}\0{dataset}", scope.as_str()),
            None => dataset.to_owned(),
        }
    }

    pub(super) fn stable_session_key(&self, root: &Path) -> Result<String, String> {
        let dataset = dataset_identity::stable_dataset_id(root)?;
        Ok(self.session_key(dataset.as_str()))
    }

    fn touch_session(&self, key: &str) {
        if let Ok(mut lru) = self.session_lru.lock() {
            lru.retain(|candidate| candidate != key);
            lru.push_back(key.to_owned());
        }
    }

    fn admit_session(&self, sessions: &mut HashMap<String, LocalSession>, key: &str) {
        while sessions.len() >= Self::MAX_RECIPES {
            let oldest = self
                .session_lru
                .lock()
                .ok()
                .and_then(|mut lru| {
                    while let Some(candidate) = lru.pop_front() {
                        if sessions.contains_key(&candidate) {
                            return Some(candidate);
                        }
                    }
                    None
                })
                .or_else(|| sessions.keys().next().cloned());
            let Some(oldest) = oldest else { break };
            // The request keeps its cloned snapshot and decoded pixels live. Evicting here only
            // discards mutable display recipe state for the least recently used inactive view.
            sessions.remove(&oldest);
        }
        self.touch_session(key);
    }
}

impl Default for SessionStore {
    fn default() -> Self {
        Self {
            view_scope: None,
            sessions: Default::default(),
            session_lru: Default::default(),
            publication_gates: Default::default(),
            revisions: Default::default(),
            dataset_versions: Default::default(),
            pixels: Default::default(),
            portable_renderer: Default::default(),
            physical_objects: Default::default(),
        }
    }
}

impl SessionStore {
    pub(super) fn with_pixels(pixels: DatasetPixels) -> Self {
        Self {
            view_scope: None,
            sessions: Default::default(),
            session_lru: Default::default(),
            publication_gates: Default::default(),
            revisions: Default::default(),
            dataset_versions: Default::default(),
            pixels,
            portable_renderer: Default::default(),
            physical_objects: Default::default(),
        }
    }

    pub(super) fn with_physical_state(mut self, root: Option<PathBuf>) -> Self {
        self.physical_objects = physical_object_store::PhysicalObjectStore::with_root(root);
        self
    }

    pub(super) fn with_dataset_versions(mut self, versions: DatasetVersionStore) -> Self {
        self.dataset_versions = versions;
        self
    }

    pub(super) fn prewarm_portable_renderer(&self) -> bool {
        #[cfg(feature = "renderer-portable")]
        {
            self.portable_renderer.prewarm()
        }
        #[cfg(not(feature = "renderer-portable"))]
        {
            false
        }
    }

    pub(super) fn source_authority(
        &self,
        _dataset: &str,
        root: &Path,
    ) -> Result<(newvolim_protocol::PinnedDatasetVersion, String), String> {
        let stable_dataset = dataset_identity::stable_dataset_id(root)?;
        let publication_gate = self.publication_gate(stable_dataset.as_str())?;
        let _publication = publication_gate
            .lock()
            .map_err(|_| "dataset publication gate was poisoned".to_owned())?;
        let publication = self
            .dataset_versions
            .version(stable_dataset.as_str())?
            .try_into()
            .map_err(|message: &'static str| message.to_owned())?;
        let revision = self.revision_for_locked(&stable_dataset, root)?;
        Ok((publication, revision))
    }

    fn attach_physical_objects(
        &self,
        root: &Path,
        mut session: LocalSession,
    ) -> Result<LocalSession, String> {
        // Unitless images remain viewable; they cannot import physical surfaces.
        if physical_object_store::PhysicalObjectStore::supports_units(&session) {
            let objects = self.physical_objects.list(root, &session)?;
            if objects.annotations.iter().any(|item| {
                matches!(
                    item.geometry,
                    newvolim_scene::AnnotationGeometry::MeshAsset(_) | newvolim_scene::AnnotationGeometry::MeshAssets(_)
                )
            }) {
                let policy = newvolim_io::LocalSourcePolicy::new([root.to_owned()])
                    .map_err(|error| error.to_string())?;
                let source = newvolim_io::LocalZarrStore::open(
                    &policy,
                    root,
                    newvolim_scene::MeshAsset::MAX_ASSET_BYTES,
                )
                .map_err(|error| error.to_string())?;
                session
                    .set_registered_surfaces_from_source(objects.annotations, &source)
                    .map_err(|error| error.to_string())?;
            } else {
                session
                    .set_registered_surfaces(objects.annotations)
                    .map_err(|error| error.to_string())?;
            }
        }
        // Keep the resolved immutable mesh packet in the canonical cached snapshot. Otherwise
        // every frame clone would reread and decode the same GLB before Palace could reuse its GPU
        // buffers. A later physical-object edit is detected by the annotation comparison in the
        // attachment method and atomically replaces this snapshot.
        if let Ok(stable_dataset) = dataset_identity::stable_dataset_id(root) {
            if let Ok(mut sessions) = self.sessions.lock() {
                sessions.insert(self.session_key(stable_dataset.as_str()), session.clone());
            }
        }
        Ok(session)
    }

    /// A snapshot of the dataset's session, opening it on first use: the dataset is opened and
    /// its default image layer prepared exactly as the desktop's open command does. The
    /// snapshot is a clone; it shares the store's WGPU device and carries the channel state as
    /// of now, so a render never holds the store's lock.
    pub(super) fn session_for(&self, _dataset: &str, root: &Path) -> Result<LocalSession, String> {
        let stable_dataset = dataset_identity::stable_dataset_id(root)?;
        let publication_gate = self.publication_gate(stable_dataset.as_str())?;
        let _publication = publication_gate
            .lock()
            .map_err(|_| "dataset publication gate was poisoned".to_owned())?;
        let source_revision = self.revision_for_locked(&stable_dataset, root)?;
        let publication = self
            .dataset_versions
            .version(stable_dataset.as_str())?
            .try_into()
            .map_err(|message: &'static str| message.to_owned())?;
        let key = self.session_key(stable_dataset.as_str());
        let requested_root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let existing = {
            let sessions = self
                .sessions
                .lock()
                .map_err(|_| "portable session store lock was poisoned".to_owned())?;
            sessions.get(&key).cloned()
        };
        if let Some(session) = existing {
            let primary_matches = session
                .source_identity(newvolim_scene::LayerId(0), session.timepoint())
                .is_ok_and(|source| {
                    source.dataset_id == stable_dataset
                        && source.publication == publication
                        && source.source_revision == source_revision
                });
            let root_matches = session
                .dataset_root()
                .map(|cached| cached.canonicalize().unwrap_or(cached) == requested_root)
                .unwrap_or(false);
            if primary_matches && root_matches {
                self.touch_session(&key);
                return self.attach_physical_objects(root, session);
            }
            if let Ok(mut sessions) = self.sessions.lock() {
                sessions.remove(&key);
            }
            if let Ok(mut lru) = self.session_lru.lock() {
                lru.retain(|candidate| candidate != &key);
            }
        }
        // Metadata opening, sampled default windows and source preparation can touch disk. Build
        // outside the registry lock so one user's new tab does not pause every established tab.
        // A same-key race is resolved below in favour of the session inserted first, preserving
        // any display edits it received while this candidate was being prepared.
        let mut session = LocalSession::with_dataset_pixels_and_renderer(
            self.pixels.clone(),
            self.portable_renderer.clone(),
        );
        session
            .open_local_omezarr(root)
            .map_err(|error| error.to_string())?;
        session
            .prepare_default_portable_image_layer()
            .map_err(|error| error.to_string())?;
        session
            .bind_image_layer_source_identity(
                newvolim_scene::LayerId(0),
                stable_dataset.clone(),
                publication,
                source_revision,
            )
            .map_err(|error| error.to_string())?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = if let Some(existing) = sessions.get(&key) {
            existing.clone()
        } else {
            self.admit_session(&mut sessions, &key);
            sessions.insert(key, session.clone());
            session
        };
        drop(sessions);
        self.touch_session(&self.session_key(stable_dataset.as_str()));
        self.attach_physical_objects(root, session)
    }

    /// Stable identity for immutable image tile URLs. Metadata is hashed only once per opened
    /// dataset; explicit dataset eviction invalidates both the session and this revision.
    pub(super) fn revision_for(&self, _dataset: &str, root: &Path) -> Result<String, String> {
        let stable_dataset = dataset_identity::stable_dataset_id(root)?;
        let publication_gate = self.publication_gate(stable_dataset.as_str())?;
        let _publication = publication_gate
            .lock()
            .map_err(|_| "dataset publication gate was poisoned".to_owned())?;
        self.revision_for_locked(&stable_dataset, root)
    }

    /// Compute/cache a revision while the caller owns this dataset's publication gate. Keeping
    /// this helper private makes it impossible for a cache insertion to race behind eviction and
    /// reintroduce pre-publication metadata.
    fn revision_for_locked(
        &self,
        stable_dataset: &newvolim_protocol::CanonicalDatasetId,
        root: &Path,
    ) -> Result<String, String> {
        {
            let revisions = self
                .revisions
                .lock()
                .map_err(|_| "dataset revision cache lock was poisoned".to_owned())?;
            // Content identity belongs to the immutable dataset, not to a tab's mutable view
            // recipe. Using `session_key` here meant a scoped request looked up
            // `scope\0dataset` but inserted `dataset`: every frame in the ordinary UI missed this
            // cache and re-hashed metadata.
            if let Some(revision) = revisions.get(stable_dataset.as_str()) {
                return Ok(revision.clone());
            }
        }
        // Hashing may touch several metadata files. Do not serialize unrelated dataset opens on
        // the map lock; a same-dataset race may compute twice, then converges on one value below.
        let metadata_revision = zarr_metadata_revision(root)?;
        let dataset_version = self.dataset_versions.version(stable_dataset.as_str())?;
        let revision = format!("dataset-v{dataset_version};{metadata_revision}");
        let mut revisions = self
            .revisions
            .lock()
            .map_err(|_| "dataset revision cache lock was poisoned".to_owned())?;
        Ok(revisions
            .entry(stable_dataset.as_str().to_owned())
            .or_insert(revision)
            .clone())
    }

    /// Forget every cached session that reads `root` (as its dataset or as an added layer) or is
    /// keyed by `dataset`, so the next request reopens the store and sees changed metadata — a
    /// pyramid level added in place. Channel edits held by those sessions are dropped with them.
    pub(super) fn evict_dataset(
        &self,
        dataset: &str,
        root: &Path,
    ) -> Result<(usize, DatasetVersion), String> {
        // Publication can atomically replace the root. In that case its inode is already new, so
        // the typed canonical ID supplied by the job hook is the only correct eviction key.
        let stable_dataset = if dataset.starts_with("ds_") {
            dataset.to_owned()
        } else {
            dataset_identity::stable_dataset_id(root)?
                .as_str()
                .to_owned()
        };
        let publication_gate = self.publication_gate(&stable_dataset)?;
        let _publication = publication_gate
            .lock()
            .map_err(|_| "dataset publication gate was poisoned".to_owned())?;
        let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let before = sessions.len();
        sessions.retain(|name, session| {
            name.rsplit_once('\0')
                .map_or(name.as_str(), |(_, suffix)| suffix)
                != stable_dataset
                && !session
                    .dataset_roots()
                    .iter()
                    .any(|reads| reads.starts_with(&root) || root.starts_with(reads))
        });
        let removed = before - sessions.len();
        if let Ok(mut lru) = self.session_lru.lock() {
            lru.retain(|key| sessions.contains_key(key));
        }
        drop(sessions);
        if let Ok(mut revisions) = self.revisions.lock() {
            revisions.remove(&stable_dataset);
        }
        let version = self.dataset_versions.bump(&stable_dataset)?;
        Ok((removed, version))
    }

    /// Add a configured dataset as a further image layer of another dataset's session. Only
    /// registry names are accepted, never paths: the registry stays the single authority.
    pub(super) fn add_layer(
        &self,
        dataset: &str,
        root: &Path,
        _layer_dataset: &str,
        layer_root: &Path,
        source_revision: &str,
        instance_id: &str,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while adding a layer".to_owned())?;
        let stable_layer = dataset_identity::stable_dataset_id(layer_root)?;
        let publication = self
            .dataset_versions
            .version(stable_layer.as_str())?
            .try_into()
            .map_err(|message: &'static str| message.to_owned())?;
        session
            .add_portable_image_layer_instance_with_publication(
                layer_root,
                stable_layer.as_str().to_owned(),
                publication,
                source_revision.to_owned(),
                instance_id.to_owned(),
            )
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    pub(super) fn remove_layer(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while removing a layer".to_owned())?;
        session
            .remove_image_layer(newvolim_scene::LayerId(layer_id))
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    pub(super) fn move_layer(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        direction: i8,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while moving a layer".to_owned())?;
        session
            .move_image_layer(newvolim_scene::LayerId(layer_id), direction)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    pub(super) fn set_layer_translation(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        translation: [f64; 3],
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while placing a layer".to_owned())?;
        session
            .set_image_layer_translation(newvolim_scene::LayerId(layer_id), translation)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    /// Replace the view session's on-top vector overlay (drawn over 3D frames).
    pub(super) fn set_top_overlay(
        &self,
        dataset: &str,
        root: &Path,
        overlay: newvolim_protocol::TopOverlay,
    ) -> Result<u64, String> {
        overlay.validate()?;
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned")?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or("portable session vanished while setting its overlay")?;
        let count = overlay.segments.len() as u64;
        session.set_top_overlay(Some(overlay));
        Ok(count)
    }

    pub(super) fn set_layer_placement(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        edit: newvolim_protocol::ImageInstancePlacementEdit,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned")?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or("portable session vanished while placing an image")?;
        let layers = session.layer_channels();
        let target = layers
            .iter()
            .find(|l| l.layer_id == layer_id)
            .ok_or("image instance is absent")?;
        if target.source_revision != edit.source_revision {
            return Err("image source revision changed; refresh before placing it".into());
        }
        let pose = validated_image_placement(session, layer_id, &edit)?;
        session
            .set_image_layer_placement(newvolim_scene::LayerId(layer_id), pose)
            .map_err(|e| e.to_string())?;
        Ok(session.layer_channels())
    }

    pub(super) fn set_layer_deformation(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        edit: newvolim_protocol::LayerDeformationEdit,
        reload: bool,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned")?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or("portable session vanished while deforming an image")?;
        let layer = newvolim_scene::LayerId(layer_id);
        // A combined edit validates the placement before anything changes, then applies the
        // field and the placement; if the placement still fails, the previous field is restored,
        // so the commit is all or nothing.
        let placement = match edit.placement.as_ref().filter(|_| !reload) {
            Some(placement) => {
                let layers = session.layer_channels();
                let target = layers
                    .iter()
                    .find(|l| l.layer_id == layer_id)
                    .ok_or("image instance is absent")?;
                if target.source_revision != placement.source_revision {
                    return Err("image source revision changed; refresh before placing it".into());
                }
                Some(validated_image_placement(session, layer_id, placement)?)
            }
            None => None,
        };
        let previous = session
            .layer_channels()
            .into_iter()
            .find(|l| l.layer_id == layer_id)
            .and_then(|l| l.deformation);
        if reload {
            session.reload_image_layer_deformation(layer)
        } else {
            session.edit_image_layer_deformation(layer, edit.field)
        }
        .map_err(|e| e.to_string())?;
        if let Some(pose) = placement {
            if let Err(error) = session.set_image_layer_placement(layer, pose) {
                let _ = session.set_image_layer_deformation(
                    layer,
                    previous.as_ref().map(|d| d.field.clone()),
                    previous.as_ref().map_or("edited", |d| d.origin.as_str()),
                );
                return Err(error.to_string());
            }
        }
        Ok(session.layer_channels())
    }

    pub(super) fn set_image_display_state(
        &self,
        dataset: &str,
        root: &Path,
        state: ImageInstanceDisplayStateRequest,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while applying display state".to_owned())?;
        session
            .apply_image_display_states(&state.instances)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    /// Show or hide one image layer of a dataset's portable session.
    pub(super) fn set_layer_visible(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        visible: bool,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while editing".to_owned())?;
        session
            .set_layer_visible(newvolim_scene::LayerId(layer_id), visible)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    /// Atomically replace scene-wide settings after validating them on a session clone.
    pub(super) fn set_settings(
        &self,
        dataset: &str,
        root: &Path,
        settings: SceneSettings,
    ) -> Result<SceneSettings, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "session vanished while setting the depth scale".to_owned())?;
        let mut next = session.clone();
        next.set_depth_scale(settings.depth_scale)
            .map_err(|error| error.to_string())?;
        next.set_timepoint(settings.timepoint)
            .map_err(|error| error.to_string())?;
        next.set_time_selection_policy(settings.time_selection_policy)
            .map_err(|error| error.to_string())?;
        *session = next;
        Ok(scene_settings(session))
    }

    pub(super) fn set_channel_state(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        channel: usize,
        state: ChannelStateInput,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while editing".to_owned())?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel,
                state.into_state()?,
            )
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }
}
