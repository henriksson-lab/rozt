//! Authored, initially empty label layers share the ordinary label pipeline.
//! Only sparse Zarr metadata is created in server state; source pixels stay immutable.
use super::{catalog::FeatureCatalog, FeatureStore};
use crate::features::{discovery, model::DatasetFeatures};
use newvolim_protocol::LabelSummary;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Server-admitted immutable image identity at annotation creation time.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct AuthoredLabelSource {
    pub locator: newvolim_protocol::CanonicalDatasetId,
    pub revision: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn metadata_axes(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(metadata_axes),
        Value::Object(map) => {
            if let Some(Value::Array(axes)) = map.get_mut("axes") {
                for axis in axes {
                    if let Some(obj) = axis.as_object_mut() {
                        if let Some(kind) = obj.remove("kind").filter(|v| !v.is_null()) {
                            obj.insert("type".into(), kind);
                        }
                    }
                }
            }
            map.values_mut().for_each(metadata_axes);
        }
        _ => {}
    }
}
impl FeatureCatalog {
    /// Whether server state holds at least one authored label layer for `root`; a directory
    /// listing only, used by the cheap source-feature presence check.
    pub(in crate::features) fn has_authored_labels(&self, root: &Path) -> bool {
        let Some(parent) = self
            .state_dataset_dir(root)
            .map(|s| s.join("authored-labels"))
        else {
            return false;
        };
        fs::read_dir(parent).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                valid_name(&entry.file_name().to_string_lossy())
                    && entry.file_type().is_ok_and(|kind| kind.is_dir())
            })
        })
    }

    pub(in crate::features) fn load_authored_labels(
        &self,
        root: &Path,
        data: &mut DatasetFeatures,
    ) -> Result<(), String> {
        let Some(parent) = self
            .state_dataset_dir(root)
            .map(|s| s.join("authored-labels"))
        else {
            return Ok(());
        };
        if !parent.is_dir() {
            return Ok(());
        }
        for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !valid_name(&name) || !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                continue;
            }
            if data.labels.iter().any(|l| l.name == name) {
                return Err(format!(
                    "authored label {name} conflicts with a source label"
                ));
            }
            let mut label = discovery::open_label(&entry.path(), name.clone())?;
            label.name = name;
            data.labels.push(label);
        }
        discovery::attach_identity_graphs(data);
        data.labels.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    }
    fn create_authored_label_metadata(
        &self,
        root: &Path,
        name: &str,
        provenance: &AuthoredLabelSource,
    ) -> Result<(), String> {
        if provenance.revision.is_empty() {
            return Err("creating an annotation requires an admitted source revision".into());
        }
        if !valid_name(name) {
            return Err(
                "Use 1–80 letters, digits, underscores or hyphens for the layer name".into(),
            );
        }
        if self.dataset(root)?.labels.iter().any(|l| l.name == name) {
            return Err(format!("label layer {name} already exists"));
        }
        let parent = self
            .state_dataset_dir(root)
            .ok_or("creating a label layer requires server state storage")?
            .join("authored-labels");
        let source = discovery::image_root(root);
        let mut metadata =
            newvolim_io::read_dataset_metadata(&source).map_err(|e| e.to_string())?;
        let mut scale = metadata
            .multiscales
            .first()
            .ok_or("source image has no multiscales")?
            .clone();
        if scale.axes.is_empty() || scale.datasets.is_empty() {
            return Err("source image has no spatial grid".into());
        }
        let channel = scale
            .axes
            .iter()
            .position(|a| a.name.eq_ignore_ascii_case("c"));
        let mut arrays = Vec::new();
        for (i, dataset) in scale.datasets.iter_mut().enumerate() {
            let info =
                newvolim_io::read_array_info(&source, &dataset.path).map_err(|e| e.to_string())?;
            if info.shape.len() != scale.axes.len() || info.shape.iter().any(|&n| n == 0) {
                return Err("source array rank or shape is invalid".into());
            }
            let mut shape = info.shape;
            if let Some(c) = channel {
                shape[c] = 1;
            }
            let chunks = shape.iter().map(|&n| n.min(64)).collect::<Vec<_>>();
            dataset.path = i.to_string();
            arrays.push((dataset.path.clone(),json!({"zarr_format":3,"node_type":"array","shape":shape,"data_type":"uint32","chunk_grid":{"name":"regular","configuration":{"chunk_shape":chunks}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"dimension_names":scale.axes.iter().map(|a|&a.name).collect::<Vec<_>>(),"attributes":{}})));
        }
        scale.name = Some(name.into());
        metadata.multiscales = vec![scale];
        metadata.omero = None;
        let mut attrs = serde_json::to_value(metadata).map_err(|e| e.to_string())?;
        metadata_axes(&mut attrs);
        attrs["image-label"] = json!({"version":"0.4"});
        attrs["rozt_authored_label"] = json!({"version":1,"source":"referenceImageGrid","initial_value":0,"source_provenance":provenance});
        fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        let final_path = parent.join(name);
        if final_path.exists() {
            return Err(format!("label layer {name} already exists"));
        }
        let stage = parent.join(format!(".creating-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&stage).map_err(|e| e.to_string())?;
        let result = (|| -> Result<(), String> {
            fs::write(
                stage.join("zarr.json"),
                serde_json::to_vec_pretty(
                    &json!({"zarr_format":3,"node_type":"group","attributes":attrs}),
                )
                .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            for (path, array) in arrays {
                let dir = stage.join(path);
                fs::create_dir(&dir).map_err(|e| e.to_string())?;
                fs::write(
                    dir.join("zarr.json"),
                    serde_json::to_vec_pretty(&array).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
            }
            discovery::open_label(&stage, name.to_string())?;
            fs::rename(&stage, &final_path).map_err(|e| format!("publish label layer: {e}"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&stage);
        }
        result?;
        self.invalidate_dataset(root)
    }
}
impl FeatureStore {
    pub(crate) fn create_authored_label(
        &self,
        root: &Path,
        name: &str,
        provenance: &AuthoredLabelSource,
    ) -> Result<LabelSummary, String> {
        self.catalog
            .create_authored_label_metadata(root, name, provenance)?;
        self.manifests()
            .read(root)?
            .labels
            .into_iter()
            .find(|l| l.name == name)
            .ok_or("new label was not discovered".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn provenance() -> AuthoredLabelSource {
        AuthoredLabelSource {
            locator: newvolim_protocol::CanonicalDatasetId::new("test-source".into()).unwrap(),
            revision: "test-source-v1".into(),
        }
    }
    fn source() -> (PathBuf, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("rozt-authored-label-{}", uuid::Uuid::new_v4()));
        let root = base.join("image");
        fs::create_dir_all(root.join("0")).unwrap();
        fs::write(root.join("zarr.json"),serde_json::to_vec(&json!({"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"t","type":"time","unit":"second"},{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.,1.,3.,2.,-4.]},{"type":"translation","translation":[0.,0.,7.,-9.,11.]}]}]}]}})).unwrap()).unwrap();
        fs::write(root.join("0/zarr.json"),serde_json::to_vec(&json!({"zarr_format":3,"node_type":"array","shape":[2,3,5,7,9],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,5,7,9]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}})).unwrap()).unwrap();
        (base, root)
    }
    #[test]
    fn empty_layers_preserve_source_grid_and_survive_catalog_reload() {
        let (base, root) = source();
        let before = fs::read(root.join("zarr.json")).unwrap();
        let store = FeatureStore::with_state_root(Some(base.join("state")));
        let summary = store
            .create_authored_label(&root, "cut_faces", &provenance())
            .unwrap();
        let published: Value = serde_json::from_slice(
            &fs::read(
                store
                    .catalog
                    .state_dataset_dir(&root)
                    .unwrap()
                    .join("authored-labels/cut_faces/zarr.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            published["attributes"]["rozt_authored_label"]["source_provenance"]["locator"],
            "test-source"
        );
        assert_eq!(
            published["attributes"]["rozt_authored_label"]["source_provenance"]["revision"],
            "test-source-v1"
        );
        assert_eq!(summary.shape_xyz, [9, 7, 5]);
        assert_eq!(summary.timepoints, 2);
        assert!(summary.identity_graph.is_some());
        let data = store.catalog.dataset(&root).unwrap();
        let label = data.labels.iter().find(|l| l.name == "cut_faces").unwrap();
        assert_eq!(label.axes, ["t", "c", "z", "y", "x"]);
        let original = newvolim_io::read_dataset_metadata(&root).unwrap();
        let authored = newvolim_io::read_dataset_metadata(&label.root).unwrap();
        assert_eq!(
            original.multiscales[0].datasets[0].coordinate_transformations,
            authored.multiscales[0].datasets[0].coordinate_transformations
        );
        assert_eq!(
            fs::read_dir(label.root.join("0")).unwrap().count(),
            1,
            "only array metadata, no chunks"
        );
        let (plane, _, _) = discovery::read_label_plane_region(
            label,
            0,
            newvolim_protocol::OrthogonalPlane::Xy,
            0,
            0,
            9,
            7,
            2,
            1,
        )
        .unwrap();
        assert!(plane.iter().all(|&v| v == 0));
        assert!(store
            .create_authored_label(&root, "cut_faces", &provenance())
            .is_err());
        assert!(store
            .create_authored_label(&root, "../bad", &provenance())
            .is_err());
        assert_eq!(fs::read(root.join("zarr.json")).unwrap(), before);
        let reloaded = FeatureStore::with_state_root(Some(base.join("state")));
        assert!(reloaded
            .manifests()
            .read(&root)
            .unwrap()
            .labels
            .iter()
            .any(|l| l.name == "cut_faces"));
        fs::remove_dir_all(base).unwrap();
    }
}
