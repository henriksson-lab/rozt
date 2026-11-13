//! Dataset-bound physical surfaces, persisted independently of QuPath annotations.
use newvolim_api_contracts::endpoints::{PhysicalObjectDisplayEdit, PhysicalObjectDocument};
use newvolim_portable::session::LocalSession;
use newvolim_scene::{AnnotationGeometry, AnnotationId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub const ID_BASE: u64 = 1 << 31;
const ID_END: u64 = (1 << 32) - 1;
const MAX_PRIMITIVES: usize = 4_000;
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    document: PhysicalObjectDocument,
    next_id: u64,
}
#[derive(Clone, Default)]
pub struct PhysicalObjectStore {
    root: Option<Arc<PathBuf>>,
    values: Arc<Mutex<HashMap<PathBuf, Stored>>>,
}
impl PhysicalObjectStore {
    pub fn with_root(root: Option<PathBuf>) -> Self {
        Self {
            root: root.map(Arc::new),
            ..Default::default()
        }
    }
    pub fn supports_units(session: &LocalSession) -> bool {
        Self::unit(session).is_ok()
    }
    fn unit(session: &LocalSession) -> Result<String, String> {
        let (_, units) = session.spatial_calibration().map_err(|e| e.to_string())?;
        let first = units[0]
            .clone()
            .ok_or("physical objects require declared XYZ units")?;
        if first.trim().is_empty() || units.iter().any(|u| u.as_deref() != Some(first.as_str())) {
            return Err("physical objects require matching XYZ units".into());
        }
        Ok(first)
    }
    fn key(root: &Path) -> Result<PathBuf, String> {
        root.canonicalize().map_err(|e| e.to_string())
    }
    fn file(&self, key: &Path) -> Option<PathBuf> {
        self.root.as_ref().map(|root| {
            root.join(format!(
                "{:x}.json",
                Sha256::digest(key.as_os_str().as_encoded_bytes())
            ))
        })
    }
    fn validate(
        document: &PhysicalObjectDocument,
        key: &Path,
        session: &LocalSession,
    ) -> Result<(), String> {
        if document.format_version != 2
            || document.dataset_root != key.display().to_string()
            || document.coordinate_units != Self::unit(session)?
        {
            return Err("physical object version, canonical dataset root or units mismatch".into());
        }
        if document.annotations.len() > 32 {
            return Err("at most 32 physical objects are allowed".into());
        }
        let mut primitives = 0;
        for item in &document.annotations {
            item.geometry.validate().map_err(|e| e.to_string())?;
            item.validate().map_err(|error| error.to_string())?;
            let primitive_count = match &item.geometry {
                AnnotationGeometry::TriangleMesh {
                    triangles,
                    wireframe,
                    ..
                } => triangles.len() * if *wireframe { 3 } else { 1 },
                AnnotationGeometry::MeshAsset(_) => 0,
                _ => {
                    return Err(
                        "physical object documents accept TriangleMesh or MeshAsset only".into(),
                    )
                }
            };
            if item.label.len() > 4096 {
                return Err("physical object label exceeds limit".into());
            }
            if item.visible {
                primitives += primitive_count;
            }
        }
        if primitives > MAX_PRIMITIVES {
            return Err("visible physical objects exceed the 4000 primitive budget; hide objects or use fewer faces".into());
        }
        Ok(())
    }
    fn load(
        &self,
        key: &Path,
        session: &LocalSession,
        values: &mut HashMap<PathBuf, Stored>,
    ) -> Result<Stored, String> {
        if let Some(stored) = values.get(key) {
            Self::validate(&stored.document, key, session)?;
            return Ok(stored.clone());
        }
        let stored = if let Some(path) = self.file(key).filter(|p| p.exists()) {
            let stored: Stored =
                serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            Self::validate(&stored.document, key, session)?;
            if stored.next_id < ID_BASE
                || stored.next_id > ID_END
                || stored
                    .document
                    .annotations
                    .iter()
                    .any(|a| a.id.0 < ID_BASE || a.id.0 >= stored.next_id)
            {
                return Err("invalid persisted physical object IDs".into());
            }
            stored
        } else {
            Stored {
                document: PhysicalObjectDocument {
                    format_version: 2,
                    dataset_root: key.display().to_string(),
                    coordinate_units: Self::unit(session)?,
                    annotations: vec![],
                },
                next_id: ID_BASE,
            }
        };
        values.insert(key.to_owned(), stored.clone());
        Ok(stored)
    }
    fn commit(
        &self,
        key: PathBuf,
        stored: Stored,
        values: &mut HashMap<PathBuf, Stored>,
    ) -> Result<PhysicalObjectDocument, String> {
        if let Some(path) = self.file(&key) {
            fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            let temp = path.with_extension("json.tmp");
            fs::write(
                &temp,
                serde_json::to_vec_pretty(&stored).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            fs::rename(temp, path).map_err(|e| e.to_string())?;
        }
        let document = stored.document.clone();
        values.insert(key, stored);
        Ok(document)
    }
    pub fn list(
        &self,
        root: &Path,
        session: &LocalSession,
    ) -> Result<PhysicalObjectDocument, String> {
        let key = Self::key(root)?;
        let mut values = self
            .values
            .lock()
            .map_err(|_| "physical object lock poisoned")?;
        Ok(self.load(&key, session, &mut values)?.document)
    }
    pub fn merge(
        &self,
        root: &Path,
        session: &LocalSession,
        document: PhysicalObjectDocument,
    ) -> Result<PhysicalObjectDocument, String> {
        self.merge_validated(root, session, document, |_| Ok(()))
    }

    /// Merge only after the complete assigned-ID document passes backend-specific validation.
    /// This is the commit boundary for external mesh assets: missing bytes, stale hashes, or an
    /// unsupported GLB cannot leave a durable annotation record behind.
    pub fn merge_validated(
        &self,
        root: &Path,
        session: &LocalSession,
        document: PhysicalObjectDocument,
        validate_assets: impl FnOnce(&[newvolim_scene::Annotation]) -> Result<(), String>,
    ) -> Result<PhysicalObjectDocument, String> {
        let key = Self::key(root)?;
        Self::validate(&document, &key, session)?;
        let mut values = self
            .values
            .lock()
            .map_err(|_| "physical object lock poisoned")?;
        let mut stored = self.load(&key, session, &mut values)?;
        for mut item in document.annotations {
            if stored.next_id >= ID_END {
                return Err("physical object ID range exhausted".into());
            }
            item.id = AnnotationId(stored.next_id);
            stored.next_id += 1;
            stored.document.annotations.push(item);
        }
        Self::validate(&stored.document, &key, session)?;
        validate_assets(&stored.document.annotations)?;
        self.commit(key, stored, &mut values)
    }
    pub fn clear(
        &self,
        root: &Path,
        session: &LocalSession,
    ) -> Result<PhysicalObjectDocument, String> {
        let key = Self::key(root)?;
        let mut values = self
            .values
            .lock()
            .map_err(|_| "physical object lock poisoned")?;
        let mut stored = self.load(&key, session, &mut values)?;
        stored.document.annotations.clear();
        self.commit(key, stored, &mut values)
    }
    pub fn remove(
        &self,
        root: &Path,
        session: &LocalSession,
        id: u64,
    ) -> Result<PhysicalObjectDocument, String> {
        let key = Self::key(root)?;
        let mut values = self
            .values
            .lock()
            .map_err(|_| "physical object lock poisoned")?;
        let mut stored = self.load(&key, session, &mut values)?;
        let index = stored
            .document
            .annotations
            .iter()
            .position(|a| a.id.0 == id)
            .ok_or("physical object ID not found")?;
        stored.document.annotations.remove(index);
        self.commit(key, stored, &mut values)
    }
    pub fn edit(
        &self,
        root: &Path,
        session: &LocalSession,
        id: u64,
        edit: PhysicalObjectDisplayEdit,
    ) -> Result<PhysicalObjectDocument, String> {
        let key = Self::key(root)?;
        let mut values = self
            .values
            .lock()
            .map_err(|_| "physical object lock poisoned")?;
        let mut stored = self.load(&key, session, &mut values)?;
        let item = stored
            .document
            .annotations
            .iter_mut()
            .find(|a| a.id.0 == id)
            .ok_or("physical object ID not found")?;
        if edit.reset_color == Some(true) && edit.color_override_srgb.is_some() {
            return Err("cannot set and reset a color override together".into());
        }
        if let Some(opacity) = edit.opacity {
            item.set_opacity(opacity)
                .map_err(|error| error.to_string())?;
        }
        if let Some(color) = edit.color_override_srgb {
            item.color_override_srgb = Some(color);
        }
        if edit.reset_color == Some(true) {
            item.color_override_srgb = None;
        }
        if let Some(label) = edit.label {
            item.label = label;
        }
        if let Some(color) = edit.color_srgb {
            item.color_srgb = color;
        }
        if let Some(visible) = edit.visible {
            item.visible = visible
        }
        if let Some(value) = edit.wireframe {
            match &mut item.geometry {
                AnnotationGeometry::TriangleMesh { wireframe, .. } => *wireframe = value,
                AnnotationGeometry::MeshAsset(asset) => asset.wireframe = value,
                _ => {}
            }
        }
        if let AnnotationGeometry::MeshAsset(asset) = &mut item.geometry {
            if let Some(value) = edit.smooth_shading {
                asset.smooth_shading = value;
            }
            if let Some(value) = edit.two_sided {
                asset.two_sided = value;
            }
        } else if edit.smooth_shading.is_some() || edit.two_sided.is_some() {
            return Err("shading and two-sided edits require a MeshAsset surface".into());
        }
        Self::validate(&stored.document, &key, session)?;
        self.commit(key, stored, &mut values)
    }
}

#[cfg(test)]
pub(crate) fn test_fixture(root: &Path) -> LocalSession {
    fs::create_dir_all(root.join("0")).unwrap();
    fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    fs::write(root.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"z","unit":"micrometer"},{"name":"y","unit":"micrometer"},{"name":"x","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5,2,0.5]},{"type":"translation","translation":[30,20,10]}]}]}]}"#).unwrap();
    fs::write(root.join("0/.zarray"),r#"{"zarr_format":2,"shape":[4,4,4],"chunks":[4,4,4],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session
}
#[cfg(test)]
mod tests {
    use super::*;
    fn document(root: &Path) -> PhysicalObjectDocument {
        PhysicalObjectDocument {
            format_version: 2,
            dataset_root: root.canonicalize().unwrap().display().to_string(),
            coordinate_units: "micrometer".into(),
            annotations: vec![newvolim_scene::Annotation::new(
                AnnotationId(0),
                "fit",
                AnnotationGeometry::TriangleMesh {
                    vertices: vec![[10., 20., 30.], [11.5, 20., 30.], [10., 26., 40.]],
                    triangles: vec![[0, 1, 2]],
                    wireframe: true,
                },
                [0, 255, 255],
            )
            .unwrap()],
        }
    }
    fn mesh_document(root: &Path) -> PhysicalObjectDocument {
        PhysicalObjectDocument {
            format_version: 2,
            dataset_root: root.canonicalize().unwrap().display().to_string(),
            coordinate_units: "micrometer".into(),
            annotations: vec![newvolim_scene::Annotation::new(
                AnnotationId(0),
                "cell surface",
                AnnotationGeometry::MeshAsset(newvolim_scene::MeshAsset {
                    path: "annotations/cell.glb".into(),
                    content_sha256: "a".repeat(64),
                    physical_units_per_asset_unit: 1.0,
                    placement: newvolim_scene::RigidPlacement::IDENTITY,
                    smooth_shading: true,
                    two_sided: false,
                    wireframe: false,
                }),
                [51, 230, 255],
            )
            .unwrap()],
        }
    }

    #[test]
    fn external_mesh_is_a_persisted_annotation_independent_of_asset_backend() {
        let data = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let session = test_fixture(data.path());
        let store = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        let saved = store
            .merge(data.path(), &session, mesh_document(data.path()))
            .unwrap();
        assert_eq!(saved.annotations[0].id.0, ID_BASE);
        // The annotation store persists the typed reference. Geometry bytes remain in the
        // dataset backend and are deliberately not copied into review-state JSON.
        let restored = PhysicalObjectStore::with_root(Some(state.path().to_owned()))
            .list(data.path(), &session)
            .unwrap();
        assert_eq!(restored, saved);
        let AnnotationGeometry::MeshAsset(asset) = &restored.annotations[0].geometry else {
            panic!("external mesh annotation changed geometry kind");
        };
        assert_eq!(asset.path, "annotations/cell.glb");
        assert_eq!(asset.content_sha256, "a".repeat(64));
    }
    #[test]
    fn physical_surfaces_persist_merge_and_survive_qupath_refresh() {
        let data = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut session = test_fixture(data.path());
        let layers = session.layer_channels().len();
        let store = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        let first = store
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        let id = first.annotations[0].id;
        assert_eq!(id.0, ID_BASE);
        let second = store
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        assert_eq!(second.annotations[1].id.0, ID_BASE + 1);
        session
            .set_registered_surfaces(second.annotations.clone())
            .unwrap();
        let point = newvolim_scene::authoring::Annotation::point(
            1.,
            1.,
            newvolim_scene::authoring::Plane::at(1, 0),
        );
        session.set_authored_annotations(&[point]).unwrap();
        assert_eq!(session.layer_channels().len(), layers);
        assert_eq!(session.annotations().len(), 3);
        assert!(session.annotations().iter().any(|a| a.id == id));
        session.set_authored_annotations(&[]).unwrap();
        assert_eq!(session.annotations().len(), 2);
        let restored = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        assert_eq!(
            serde_json::to_value(restored.list(data.path(), &session).unwrap()).unwrap(),
            serde_json::to_value(&second).unwrap()
        );
        restored
            .edit(
                data.path(),
                &session,
                id.0,
                PhysicalObjectDisplayEdit {
                    visible: Some(false),
                    wireframe: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        let restored = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        assert!(!restored.list(data.path(), &session).unwrap().annotations[0].visible);
        restored.clear(data.path(), &session).unwrap();
        let third = restored
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        assert_eq!(third.annotations[0].id.0, ID_BASE + 2);
    }
    #[test]
    fn physical_entity_edit_and_delete_persist_without_affecting_other_objects() {
        let data = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let session = test_fixture(data.path());
        let store = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        store
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        let before = store
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        let first = before.annotations[0].id.0;
        let edited = store
            .edit(
                data.path(),
                &session,
                first,
                PhysicalObjectDisplayEdit {
                    label: Some("Renamed surface".into()),
                    color_srgb: Some([12, 34, 56]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(edited.annotations[0].label, "Renamed surface");
        assert_eq!(edited.annotations[0].color_srgb, [12, 34, 56]);
        assert!(store
            .edit(
                data.path(),
                &session,
                first,
                PhysicalObjectDisplayEdit {
                    label: Some("x".repeat(4097)),
                    ..Default::default()
                }
            )
            .is_err());
        let reloaded = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        assert_eq!(
            serde_json::to_value(reloaded.list(data.path(), &session).unwrap()).unwrap(),
            serde_json::to_value(&edited).unwrap()
        );
        assert!(reloaded.remove(data.path(), &session, first + 123).is_err());
        let remaining = reloaded.remove(data.path(), &session, first).unwrap();
        assert_eq!(remaining.annotations.len(), 1);
        assert_eq!(
            serde_json::to_value(&remaining.annotations[0]).unwrap(),
            serde_json::to_value(&before.annotations[1]).unwrap()
        );
        let reloaded = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        assert_eq!(
            reloaded
                .list(data.path(), &session)
                .unwrap()
                .annotations
                .len(),
            1
        );
        let added = reloaded
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        assert_eq!(added.annotations[1].id.0, ID_BASE + 2);
    }
    #[test]
    fn physical_surface_appearance_is_backward_compatible_persistent_and_resettable() {
        let data = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let session = test_fixture(data.path());
        let store = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        let mut legacy = serde_json::to_value(document(data.path())).unwrap();
        legacy["annotations"][0]
            .as_object_mut()
            .unwrap()
            .remove("opacity");
        legacy["annotations"][0]
            .as_object_mut()
            .unwrap()
            .remove("color_override_srgb");
        let first = store
            .merge(
                data.path(),
                &session,
                serde_json::from_value(legacy).unwrap(),
            )
            .unwrap();
        let id = first.annotations[0].id.0;
        assert_eq!(first.annotations[0].opacity(), 1.0);
        let edited = store
            .edit(
                data.path(),
                &session,
                id,
                PhysicalObjectDisplayEdit {
                    opacity: Some(0.35),
                    color_override_srgb: Some([100, 20, 30]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            edited.annotations[0].color_srgb,
            first.annotations[0].color_srgb
        );
        assert_eq!(
            edited.annotations[0].color_override_srgb,
            Some([100, 20, 30])
        );
        assert_eq!(edited.annotations[0].opacity(), 0.35);
        for opacity in [-0.01, 1.01, f32::NAN, f32::INFINITY] {
            assert!(store
                .edit(
                    data.path(),
                    &session,
                    id,
                    PhysicalObjectDisplayEdit {
                        opacity: Some(opacity),
                        ..Default::default()
                    }
                )
                .is_err());
        }
        let restored = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        assert_eq!(
            serde_json::to_value(restored.list(data.path(), &session).unwrap()).unwrap(),
            serde_json::to_value(&edited).unwrap()
        );
        let reset = restored
            .edit(
                data.path(),
                &session,
                id,
                PhysicalObjectDisplayEdit {
                    reset_color: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(reset.annotations[0].color_override_srgb, None);
        assert_eq!(
            reset.annotations[0].color_srgb,
            first.annotations[0].color_srgb
        );
        assert_eq!(reset.annotations[0].opacity(), 0.35);
    }
    #[test]
    fn physical_surface_rejections_are_atomic() {
        let data = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let session = test_fixture(data.path());
        let store = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        let first = store
            .merge(data.path(), &session, document(data.path()))
            .unwrap();
        let mut variants = vec![];
        let mut invalid = document(data.path());
        invalid.coordinate_units = "nanometer".into();
        variants.push(invalid);
        let mut invalid = document(data.path());
        invalid.dataset_root = "/wrong".into();
        variants.push(invalid);
        let mut invalid = document(data.path());
        if let AnnotationGeometry::TriangleMesh { triangles, .. } =
            &mut invalid.annotations[0].geometry
        {
            *triangles = vec![[0, 1, 99]];
        }
        variants.push(invalid);
        for invalid in variants {
            assert!(store.merge(data.path(), &session, invalid).is_err());
            assert_eq!(
                serde_json::to_value(store.list(data.path(), &session).unwrap()).unwrap(),
                serde_json::to_value(&first).unwrap()
            );
        }
    }
    #[test]
    #[ignore = "requires ROZT_SURFACE_TEST_DOCUMENT pointing to an existing subslice nativev2 export"]
    fn physical_surface_real_export_round_trip() {
        let path = std::env::var_os("ROZT_SURFACE_TEST_DOCUMENT").expect("set test document path");
        let document: PhysicalObjectDocument =
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let root = PathBuf::from(&document.dataset_root);
        let mut session = LocalSession::default();
        let summary = session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let state = tempfile::tempdir().unwrap();
        let store = PhysicalObjectStore::with_root(Some(state.path().to_owned()));
        let saved = store.merge(&root, &session, document.clone()).unwrap();
        session
            .set_registered_surfaces(saved.annotations.clone())
            .unwrap();
        session.set_authored_annotations(&[]).unwrap();
        assert_eq!(session.annotations(), saved.annotations);
        let loaded = PhysicalObjectStore::with_root(Some(state.path().to_owned()))
            .list(&root, &session)
            .unwrap();
        assert_eq!(loaded.annotations, saved.annotations);
        assert_eq!(
            loaded.annotations[0].geometry,
            document.annotations[0].geometry
        );
        println!(
            "real export: shape {:?}, units {}, objects {}, root {}",
            summary.voxel_shape_xyz,
            loaded.coordinate_units,
            loaded.annotations.len(),
            loaded.dataset_root
        );
    }
}
