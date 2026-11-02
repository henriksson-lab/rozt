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

pub(crate) mod layer;
use layer::AnnotationLayer;

pub(super) const fn annotation_layer_schema_version() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AnnotationLayerDescriptor {
    pub(super) kind: AnnotationLayerKind,
    pub(super) schema_version: u32,
    pub(super) dataset_id: String,
    pub(super) source_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) coordinate_system: Option<LandmarkCoordinateSystem>,
}

pub(super) fn is_descendant(items: &[Annotation], child: u64, ancestor: u64) -> bool {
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

pub(super) fn validate_annotation(item: &Annotation) -> Result<(), String> {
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

pub(super) fn validate_landmark(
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

pub(super) fn validate_landmark_coordinate_system(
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

mod binding_cache;
use binding_cache::AnnotationBindingCache;

pub(crate) mod owner;
#[cfg(test)]
use owner::AnnotationStore;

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

mod roi;
use roi::is_axis_aligned_roi;
use roi::roi_backend;
use roi::roi_row_to_annotation;
use roi::roi_rows_from_csv;
use roi::roi_rows_from_json;
use roi::roi_rows_from_parquet;
use roi::table_attributes;
use roi::RoiScale;

static METADATA_TEMP_ID: AtomicU64 = AtomicU64::new(1);

mod persistence;
use persistence::atomic_write_file;
use persistence::load_dataset;
use persistence::safe_name;
use persistence::with_retained_annotation_group;
use persistence::write_group_metadata_locked;
use persistence::write_roi_group_metadata_locked;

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
