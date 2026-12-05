use super::discovery::{declares_overlay, hashed_color, hashed_domain_color, overlay_source};
use super::operations::splitmix64;
use super::table_metadata::{length_unit_meters, physical_column_unit};
use super::*;
use super::{object_io::trail_event_color, store::FeatureStore};
use newvolim_protocol::{
    label_map::{EntityKey, IdScope, RelationKind, ScopedId, TrackingEditOperation},
    DaughterOutcome, DivisionOutcome, ExportPopulation, ExportRequest, GateClause, GateDefinition,
    GateEvaluateRequest, GatePlotRequest, GateReviewMutation, GateReviewOperation,
    LineageAnnotationMutation, LineageAnnotationOperation, LineagePropertyTarget,
    ObjectOverlayRequest, OrthogonalPlane, ReviewMutation, ReviewOperation, SelectedLabel3dRequest,
    TrackingEditRequest,
};
use ngff_label_map::{IdentityGraph, RelationKind as EngineRelationKind};
use std::collections::BTreeSet;
use std::fs;

fn contains_rust_identifier(source: &str, wanted: &str) -> bool {
    source
        .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .any(|identifier| identifier == wanted)
}

#[test]
fn feature_store_keeps_typed_collaborators_and_exact_child_dependencies() {
    let store = include_str!("store.rs");
    for collaborator in [
        "fn labels(&self) -> LabelFeatures",
        "fn tracking(&self) -> TrackingFeatures",
        "fn manifests(&self) -> FeatureManifestReader",
        "fn overlays(&self) -> OverlayFeatures",
        "fn segment_maps(&self) -> segment_map::SegmentMapFeatures",
    ] {
        assert!(store.contains(collaborator), "missing {collaborator}");
    }

    for (name, source) in [
        ("catalog", include_str!("store/catalog.rs")),
        ("query store", include_str!("store/query_store.rs")),
        ("label state", include_str!("store/labels/state.rs")),
        ("tracking state", include_str!("store/tracking/state.rs")),
        (
            "review/gate store",
            include_str!("store/review_gate_store.rs"),
        ),
        ("overlay service", include_str!("store/overlays.rs")),
        ("manifest reader", include_str!("store/manifest.rs")),
        ("tracking service", include_str!("store/tracking/mod.rs")),
        ("label service", include_str!("store/labels/mod.rs")),
    ] {
        assert!(
            !source.contains("use super::*")
                && !source.contains("use super::super::{")
                && !source.contains("use super::super::super::{"),
            "{name} rebuilt a parent-module prelude"
        );
    }

    for misplaced in [
        "fn scene_markers(",
        "fn object_markers(",
        "fn manifest(",
        "fn mutate_tracking_identity(",
        "fn validate_identity_generation(",
    ] {
        assert!(
            !store.contains(misplaced),
            "FeatureStore regained capability implementation {misplaced}"
        );
    }
}

#[test]
fn feature_models_and_operations_have_one_way_ownership() {
    let model = include_str!("model.rs");
    let operations = include_str!("operations.rs");
    let identity = include_str!("store/labels/identity.rs");
    let segment_maps = include_str!("store/labels/identity_segment_maps.rs");
    let proofreading = include_str!("store/labels/proofreading_context.rs");
    let segment_map_service = include_str!("store/labels/segment_map.rs");
    let dense_edits = include_str!("dense_label_edits.rs");
    let label_service = include_str!("store/labels/mod.rs");
    let tracking_service = include_str!("store/tracking/mod.rs");
    let feature_store = include_str!("store.rs");
    let table_metadata = include_str!("table_metadata.rs");
    let label_metadata = include_str!("label_metadata.rs");
    let region_graph = include_str!("store/labels/region_graph.rs");
    let object_io = include_str!("object_io.rs");
    let measurements = include_str!("measured_features.rs");
    let segmentation_summary = include_str!("segmentation_summary.rs");
    let root = include_str!("mod.rs");
    assert!(!model.contains("use super::*"));
    assert!(!contains_rust_identifier(model, "FeatureStore"));
    assert!(!model.contains("discovery::") && !model.contains("object_io::"));
    assert!(operations.contains("use super::model::"));
    assert!(!contains_rust_identifier(operations, "FeatureStore"));
    assert!(identity.contains("identity_segment_maps::IdentitySegmentMaps"));
    assert!(!contains_rust_identifier(identity, "FeatureStore"));
    assert!(identity.contains("model::{DatasetFeatures, LabelLayer, ObjectTable}"));
    assert!(!identity.contains("use super::*"));
    assert!(segment_maps.contains("struct IdentitySegmentMaps"));
    assert!(segment_maps.contains("cache: SegmentMapCache"));
    assert!(segment_maps.contains("state_root: Option<Arc<PathBuf>>"));
    assert!(proofreading.contains("catalog: FeatureCatalog"));
    assert!(proofreading.contains("labels: LabelFeatureStore"));
    assert!(proofreading.contains("identity_maps: IdentitySegmentMaps"));
    assert!(!contains_rust_identifier(proofreading, "FeatureStore"));
    assert!(!contains_rust_identifier(
        segment_map_service,
        "FeatureStore"
    ));
    assert!(!segment_map_service.contains("self.store"));
    assert!(!segment_map_service.contains("mod tests"));
    assert!(!contains_rust_identifier(dense_edits, "FeatureStore"));
    assert!(!feature_store.contains("FeatureReadContext"));
    assert!(!contains_rust_identifier(label_service, "FeatureStore"));
    assert!(!contains_rust_identifier(tracking_service, "FeatureStore"));
    assert!(!label_service.contains("self.store"));
    assert!(!tracking_service.contains("self.store"));
    assert!(label_service.contains("fn render_staged_label_plane_tile"));
    assert!(label_service.contains("enum LabelReviewFilter"));
    assert!(!root.contains("fn render_staged_label_plane_tile"));
    assert!(!root.contains("enum LabelReviewFilter"));
    assert!(!feature_store.contains("server_services"));
    assert!(!feature_store.contains("published_scientific_revision"));
    assert!(table_metadata.contains("struct MeasurementBinding"));
    assert!(table_metadata.contains("fn table_region"));
    assert!(table_metadata.contains("fn length_unit_meters"));
    assert!(!object_io.contains("discovery::"));
    assert!(!object_io.contains("measured_features"));
    assert!(!measurements.contains("object_io::"));
    assert!(!contains_rust_identifier(measurements, "FeatureStore"));
    assert!(!measurements.contains("tracking_fixture"));
    assert!(label_metadata.contains("fn discover_region_graph"));
    assert!(!include_str!("discovery.rs").contains("segment_map::discover_region_graph"));
    assert!(!segment_map_service.contains("fn discover_region_graph"));
    assert!(region_graph.contains("struct RegionGraphCache"));
    assert!(!include_str!("store/labels/state.rs").contains("segment_map::RegionGraphCache"));
    assert!(!segment_map_service.contains("struct RegionGraphCache"));
    assert!(segmentation_summary.contains("use super::model::DatasetFeatures"));
    assert!(!segmentation_summary.contains("use super::*"));
    assert!(!root.contains("LabelIdentityResolver"));
    // The composition root wires feature services; it must not depend on their domain records.
    assert!(!feature_store.contains("model::"));

    for (name, source) in [
        ("discovery", include_str!("discovery.rs")),
        ("object I/O", include_str!("object_io.rs")),
        ("measurements", include_str!("measured_features.rs")),
        ("catalog", include_str!("store/catalog.rs")),
        (
            "review/gate store",
            include_str!("store/review_gate_store.rs"),
        ),
    ] {
        assert!(
            source.contains("model::"),
            "{name} does not import its domain model owner directly"
        );
        assert!(
            !source.contains("use super::*"),
            "{name} rebuilt the feature parent as a prelude"
        );
    }
}

fn write_dataset_group(root: &std::path::Path) {
    fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write_dataset_group(root.path());
    let label = root.path().join("labels/nuclei");
    fs::create_dir_all(label.join("0")).unwrap();
    fs::create_dir_all(root.path().join("tables/cells")).unwrap();
    fs::create_dir_all(root.path().join("tables/nucleus_features")).unwrap();
    fs::write(label.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}],"image-label":{"colors":[[16777217,10,20,30,255]]}}"#).unwrap();
    fs::write(label.join("0/.zarray"),r#"{"zarr_format":2,"shape":[1,2,3],"chunks":[1,2,3],"dtype":"<u4","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
    let ids = [0u32, 16_777_217, 2, 16_777_217, 2, 2];
    let bytes = ids
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    fs::write(label.join("0/0.0.0"), bytes).unwrap();
    fs::write(
        root.path().join("tables/cells/table.csv"),
        "id,x,y,score,class\n7,1,0,0.25,A\n8,2,1,0.9,B\n9,0,1,0.5,A\n",
    )
    .unwrap();
    fs::write(
        root.path().join("tables/nucleus_features/.zattrs"),
        r#"{"type":"feature_table","region":{"path":"../labels/nuclei"}}"#,
    )
    .unwrap();
    fs::write(
        root.path().join("tables/nucleus_features/table.csv"),
        "label_id,area\n16777217,42\n2,9\n",
    )
    .unwrap();
    fs::write(root.path().join("atlas.jsonl"),"{\"id\":16777217,\"name\":\"Exact region\",\"acronym\":\"EX\"}\n{\"id\":2,\"name\":\"Other\"}\n").unwrap();
    root
}

#[test]
fn categorical_masks_use_nearest_voxel_centres_after_placement() {
    let root = fixture();
    let store = FeatureStore::default();
    let request: SelectedLabel3dRequest = serde_json::from_value(
        serde_json::json!({"name":"nuclei","all":true,"selections":[],"opacity":1.0}),
    )
    .unwrap();
    let set = store
        .overlays()
        .scene_markers(root.path(), &[], &[request], [2., 3., 5.], 100)
        .unwrap();
    let mask = &set.masks[0];
    assert_eq!(mask.sample_scene_rgba([2., 0., 0.]), [10, 20, 30, 255]);
    assert_eq!(mask.sample_scene_rgba([1.02, 0., 0.]), [10, 20, 30, 255]);
    assert_eq!(mask.sample_scene_rgba([0.98, 0., 0.]), [0; 4]);
    let pose = newvolim_protocol::RigidPlacement::new([0.5; 4], [7., 8., 9.]).unwrap();
    let placed = set.placed_by(pose).unwrap();
    assert_eq!(
        placed.masks[0].sample_scene_rgba(pose.transform_point([2., 0., 0.])),
        [10, 20, 30, 255]
    );
}

/// A `[t, y, x]` label of three frames, each 2 x 2, whose ids encode the frame: frame `t`
/// holds `100 * (t + 1) + 1` everywhere except a background pixel.
fn timed_fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write_dataset_group(root.path());
    let label = root.path().join("labels/cells");
    fs::create_dir_all(label.join("0")).unwrap();
    fs::write(label.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#).unwrap();
    fs::write(label.join("0/.zarray"),r#"{"zarr_format":2,"shape":[3,2,2],"chunks":[1,2,2],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
    for t in 0..3u64 {
        let id = 100 * (t + 1) + 1;
        let ids = [0u64, id, id, id];
        fs::write(
            label.join(format!("0/{t}.0.0")),
            ids.into_iter()
                .flat_map(u64::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }
    fs::create_dir_all(root.path().join("tables/detections")).unwrap();
    fs::write(
        root.path().join("tables/detections/table.csv"),
        "detection_id,t_index,x,y,track_id,signal\n101,0,1,1,101,5\n201,1,1,1,101,6\n301,2,1,1,101,7\n302,2,0,1,302,1\n",
    )
    .unwrap();
    root
}

#[test]
fn a_timed_label_follows_the_requested_timepoint() {
    let root = timed_fixture();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    assert_eq!(manifest.labels[0].timepoints, 3);
    assert_eq!(manifest.labels[0].shape_xyz, [2, 2, 1]);
    let identities = manifest.labels[0].identity_graph.as_ref().unwrap();
    assert_eq!(identities.stored_domain, identities.default_display_domain);
    assert_eq!(
        identities.domains[&identities.stored_domain].scope,
        IdScope::Timepoint,
        "an undeclared legacy time series must not silently treat repeated frame IDs as global"
    );
    for t in 0..3u32 {
        let picked = store
            .labels()
            .inspect_label_at(root.path(), "cells", 1, 0, 0, t)
            .unwrap();
        assert_eq!(picked.id, 100 * (u64::from(t) + 1) + 1);
    }
    // Beyond the extent clamps to the last frame; a timeless request reads frame 0.
    assert_eq!(
        store
            .labels()
            .inspect_label_at(root.path(), "cells", 1, 0, 0, 9)
            .unwrap()
            .id,
        301
    );
    assert_eq!(
        store
            .labels()
            .inspect_label(root.path(), "cells", 1, 0, 0)
            .unwrap()
            .id,
        101
    );
    // Tiles differ between frames.
    let tile = |t| {
        store
            .labels()
            .label_tile_at(
                root.path(),
                "cells",
                0,
                0,
                0,
                512,
                false,
                false,
                None,
                None,
                1.0,
                0,
                t,
                None,
                None,
                None,
            )
            .unwrap()
    };
    assert_ne!(tile(0), tile(1));
    assert_eq!(tile(2), tile(7));
}

#[test]
fn a_timed_object_table_answers_one_timepoint_at_a_time() {
    let root = timed_fixture();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    let summary = &manifest.objects[0];
    assert_eq!(summary.time_column.as_deref(), Some("t_index"));
    assert_eq!(summary.timepoints, Some(3));
    let everywhere = [-10.0, 10.0, -10.0, 10.0, -10.0, 10.0];
    let ids = |time| {
        store
            .tracking()
            .query_objects_filtered(
                root.path(),
                "detections",
                everywhere,
                100,
                false,
                None,
                true,
                time,
            )
            .unwrap()
            .points
            .into_iter()
            .filter_map(|p| p.id)
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(ids(None).len(), 4, "no timepoint: every row, as before");
    assert_eq!(ids(Some(0)), [101].into());
    assert_eq!(ids(Some(2)), [301, 302].into());
    assert!(ids(Some(5)).is_empty());
    // The frame clause scopes gating to one timepoint.
    let gate = GateDefinition {
        all: vec![GateClause::Frame {
            frame: FrameGate { t: 2 },
        }],
    };
    let mask = super::review::ReviewFeatures::gate_mask(
        super::review::ReviewFeatures::table(
            &store.reviews().dataset(root.path()).unwrap(),
            "detections",
        )
        .unwrap(),
        &gate,
    )
    .unwrap();
    assert_eq!(mask.iter().filter(|m| **m).count(), 2);
    // A table without time ignores the timepoint.
    let timeless = fixture();
    let all = store
        .tracking()
        .query_objects_filtered(
            timeless.path(),
            "cells",
            everywhere,
            100,
            false,
            None,
            true,
            Some(1),
        )
        .unwrap();
    assert_eq!(all.total, 3);
}

#[test]
fn a_native_table_takes_time_from_its_t_index_coordinate() {
    use ngff_object_table::{
        ColumnRole, ColumnSpec, CoordinateColumn, DType, SpatialIndexSpec, TableSpec, TableWriter,
    };
    let root = tempfile::tempdir().unwrap();
    write_dataset_group(root.path());
    let coordinate = |axis: &str| CoordinateColumn {
        axis: axis.into(),
        column: axis.into(),
    };
    let spec = TableSpec::new(
        3,
        8,
        "../../",
        "detection_id",
        vec![
            ColumnSpec::new("detection_id", DType::U64, ColumnRole::Identity),
            ColumnSpec::new("t", DType::F64, ColumnRole::Coordinate),
            ColumnSpec::new("y", DType::F64, ColumnRole::Coordinate),
            ColumnSpec::new("x", DType::F64, ColumnRole::Coordinate),
        ],
        SpatialIndexSpec {
            coordinates: vec![coordinate("t"), coordinate("y"), coordinate("x")],
            tile_shape: vec![1, 16, 16],
            grid_shape: vec![2, 1, 1],
            tile_order: "row_major".into(),
            within_tile_order: "lexicographic_coordinates_then_identity".into(),
            downsample: Some(vec![false, true, true]),
        },
    );
    let writer = TableWriter::create(root.path().join("tables/cells"), spec).unwrap();
    writer.write_u64("detection_id", 0, &[1, 2, 3]).unwrap();
    writer.write_f64("t", 0, &[0.0, 0.0, 1.0]).unwrap();
    writer.write_f64("y", 0, &[1.0, 2.0, 3.0]).unwrap();
    writer.write_f64("x", 0, &[1.0, 2.0, 3.0]).unwrap();
    writer
        .write_identity_index(0, &[1, 2, 3], &[0, 1, 2])
        .unwrap();
    writer.write_spatial_index(&[0, 2], &[2, 1]).unwrap();
    writer.finish().unwrap();
    let store = FeatureStore::default();
    let summary = &store.manifests().read(root.path()).unwrap().objects[0];
    assert_eq!(summary.time_column.as_deref(), Some("t"));
    assert_eq!(summary.timepoints, Some(2));
    let frame1 = store
        .tracking()
        .query_objects_filtered(
            root.path(),
            "cells",
            [0.0, 9.0, 0.0, 9.0, -1.0, 1.0],
            10,
            false,
            None,
            true,
            Some(1),
        )
        .unwrap();
    assert_eq!(
        frame1.points.iter().map(|p| p.id).collect::<Vec<_>>(),
        vec![Some(3)]
    );
}

#[test]
fn an_overlay_dataset_keeps_features_apart_from_its_source_image() {
    let base = tempfile::tempdir().unwrap();
    let image = base.path().join("plate.zarr/A/1/0");
    fs::create_dir_all(&image).unwrap();
    fs::write(
        image.join(".zattrs"),
        r#"{"multiscales":[{"axes":[{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#,
    )
    .unwrap();
    let overlay = base.path().join("results/A-1");
    fs::create_dir_all(overlay.join("tables/cells")).unwrap();
    fs::write(overlay.join("tables/cells/table.csv"), "id,x,y\n1,0,0\n").unwrap();
    fs::write(
        overlay.join("zarr.json"),
        r#"{"zarr_format":3,"node_type":"group","attributes":{"overlay":{"version":1,"source":"../../plate.zarr/A/1/0"}}}"#,
    )
    .unwrap();
    assert!(declares_overlay(&overlay));
    assert!(!declares_overlay(&image));
    assert_eq!(
        overlay_source(&overlay),
        Some(image.canonicalize().unwrap())
    );
    let store = FeatureStore::default();
    assert_eq!(
        store.manifests().read(&overlay).unwrap().objects[0].name,
        "cells"
    );
    assert!(store.manifests().read(&image).unwrap().objects.is_empty());
    // A source that does not exist resolves to nothing.
    fs::write(
        overlay.join("zarr.json"),
        r#"{"zarr_format":3,"node_type":"group","attributes":{"overlay":{"version":1,"source":"../missing"}}}"#,
    )
    .unwrap();
    assert_eq!(overlay_source(&overlay), None);
}

/// A tracking result as an older tracker wrote it: CSV detections, tracks and links, and a
/// `tracking/cells/tracking-summary.json`, no declared roles. Track 1 (t 0-1) divides into
/// 2 and 3 (t 2); track 9 lives alone at t 0-2. The stage drifts 2 voxels in x per frame.
pub(super) fn tracking_fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write_dataset_group(root.path());
    let label = root.path().join("labels/cells");
    fs::create_dir_all(label.join("0")).unwrap();
    fs::write(label.join(".zattrs"),r#"{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#).unwrap();
    fs::write(label.join("0/.zarray"),r#"{"zarr_format":2,"shape":[3,1,3],"chunks":[1,1,3],"dtype":"<u8","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
    for (t, ids) in [[1u64, 9, 0], [2, 10, 0], [3, 4, 11]]
        .into_iter()
        .enumerate()
    {
        fs::write(
            label.join(format!("0/{t}.0.0")),
            ids.into_iter()
                .flat_map(u64::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }
    for name in ["cells", "cells-tracks", "cells-links"] {
        fs::create_dir_all(root.path().join("tables").join(name)).unwrap();
    }
    fs::write(
        root.path().join("tables/cells/table.csv"),
        "detection_id,t_index,x,y,track_id,signal\n1,0,10,10,1,1\n2,1,12,10,1,2\n3,2,10,10,3,5\n4,2,18,10,4,7\n9,0,50,50,9,3\n10,1,52,50,9,3\n11,2,54,50,9,3\n",
    )
    .unwrap();
    fs::write(
        root.path().join("tables/cells-tracks/table.csv"),
        "track_id,t,x,y,start_reason,end_reason\n1,0,10,10,0,3\n3,2,10,10,3,0\n4,2,18,10,3,0\n9,0,50,50,0,0\n",
    )
    .unwrap();
    fs::write(
        root.path().join("tables/cells-links/table.csv"),
        "link_id,t,x,y,from_id,to_id,kind\n1,0,10,10,1,2,0\n2,1,12,10,2,3,1\n3,1,12,10,2,4,1\n4,0,50,50,9,10,0\n5,1,52,50,10,11,0\n",
    )
    .unwrap();
    fs::create_dir_all(root.path().join("tracking/cells")).unwrap();
    fs::write(
        root.path().join("tracking/cells/tracking-summary.json"),
        r#"{"tracking":{"linker":"segment-lap","drift_offsets_physical":[[0,0],[0,2],[0,4]]}}"#,
    )
    .unwrap();
    root
}

#[test]
fn detection_masks_can_be_colored_by_track_or_lineage_without_a_track_raster() {
    let root = tracking_fixture();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    let metadata = manifest.labels[0].identity_graph.as_ref().unwrap();
    let domain = |role: &str| {
        metadata
            .domains
            .iter()
            .find_map(|(id, domain)| (domain.role == role).then_some(id))
            .unwrap()
    };
    let track_generation = manifest.labels[0]
        .identity_generations
        .get(domain("track"))
        .unwrap()
        .clone();
    let track_domain = super::label_map_adapter::domain_to_engine(domain("track"));
    let engine_track_generation = super::label_map_adapter::generation_to_engine(&track_generation);
    store
        .labels()
        .validate_identity_generation(
            root.path(),
            "cells",
            Some(&track_domain),
            Some(&engine_track_generation),
        )
        .unwrap();
    assert!(store
        .labels()
        .validate_identity_generation(
            root.path(),
            "cells",
            Some(&track_domain),
            Some(&ngff_label_map::Generation(Vec::new())),
        )
        .is_err());
    let render = |t, color_domain| {
        store
            .labels()
            .label_plane_rgba_at(
                root.path(),
                "cells",
                OrthogonalPlane::Xy,
                0,
                0,
                0,
                0,
                512,
                false,
                false,
                None,
                None,
                1.0,
                t,
                None,
                None,
                color_domain,
            )
            .unwrap()
            .pixels()
            .as_chunks::<4>()
            .0
            .to_vec()
    };
    let default_t0 = render(0, None);
    let default_t1 = render(1, None);
    assert_ne!(default_t0[0], default_t1[0], "detection IDs differ");
    let track_t0 = render(0, Some(&track_domain));
    let track_t1 = render(1, Some(&track_domain));
    assert_eq!(track_t0[0], track_t1[0], "track 1 keeps one color");
    let lineage_domain = super::label_map_adapter::domain_to_engine(domain("lineage"));
    let lineage_t2 = render(2, Some(&lineage_domain));
    assert_eq!(
        lineage_t2[0], lineage_t2[1],
        "daughter tracks 3 and 4 share lineage 1 color"
    );
    assert!(metadata
        .relations
        .iter()
        .any(|relation| relation.kind == RelationKind::Column));
    let at_t0 = store
        .labels()
        .inspect_label_at(root.path(), "cells", 0, 0, 0, 0)
        .unwrap();
    let at_t1 = store
        .labels()
        .inspect_label_at(root.path(), "cells", 0, 0, 0, 1)
        .unwrap();
    assert_eq!(at_t0.display_entity.as_ref().unwrap().id.local_id, 1);
    assert_eq!(at_t1.display_entity.as_ref().unwrap().id.local_id, 2);
    assert_eq!(at_t0.related_entities["track"].id.local_id, 1);
    assert_eq!(at_t1.related_entities["track"].id.local_id, 1);
    assert_eq!(at_t0.related_entities["lineage"].id.local_id, 1);
    let selected_track = store
        .overlays()
        .scene_markers(
            root.path(),
            &[],
            &[SelectedLabel3dRequest {
                name: "cells".into(),
                all: false,
                selections: vec![newvolim_protocol::SelectedLabel3dSelection {
                    id: 2,
                    entity: Some(EntityKey {
                        domain: domain("track").clone(),
                        id: ScopedId::dataset(1),
                    }),
                    color: Some([0, 229, 255]),
                    identity_generation: Some(track_generation),
                }],
                color_domain: None,
                shaded: true,
                opacity: 220.0 / 255.0,
                surface_only: true,
                exclude_volume_boundary: false,
                t: 1,
                segment_map_revision: None,
            }],
            [1.0; 3],
            50_000,
        )
        .unwrap();
    assert_eq!(selected_track.masks.len(), 1);
    assert!(selected_track.masks[0]
        .palette_indices
        .iter()
        .any(|index| *index != 0));
}

#[test]
fn tracking_edits_are_revisioned_persisted_and_rebuild_durable_tracks() {
    let root = tracking_fixture();
    let state = tempfile::tempdir().unwrap();
    let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
    let edit = store
        .tracking()
        .mutate_identity(
            root.path(),
            "cells",
            TrackingEditRequest {
                expected_revision: 0,
                transaction_id: Some("split-at-1".into()),
                operation: TrackingEditOperation::Unlink {
                    from: ScopedId::at_time(0, 1),
                    to: ScopedId::at_time(1, 2),
                },
            },
        )
        .unwrap();
    assert_eq!(edit.revision, 1);
    assert_eq!(edit.edit.transaction_id.as_deref(), Some("split-at-1"));
    let first = store
        .tracking()
        .tracking_resolve(root.path(), "cells", 1)
        .unwrap();
    let second = store
        .tracking()
        .tracking_resolve(root.path(), "cells", 2)
        .unwrap();
    assert_ne!(first.track_id, second.track_id);
    assert!(store
        .tracking()
        .mutate_identity(
            root.path(),
            "cells",
            TrackingEditRequest {
                expected_revision: 0,
                transaction_id: None,
                operation: TrackingEditOperation::Link {
                    from: ScopedId::at_time(0, 1),
                    to: ScopedId::at_time(1, 2),
                    kind: 0,
                },
            },
        )
        .unwrap_err()
        .contains("revision conflict"));
}

#[test]
fn trails_dash_gaps_inside_a_track_and_mark_merges() {
    let root = tracking_fixture();
    // Track 9 misses t 1; tracks 3 and 4 merge into 20 at t 3.
    fs::write(
        root.path().join("tables/cells/table.csv"),
        "detection_id,t_index,x,y,track_id\n1,0,10,10,1\n2,1,12,10,1\n3,2,10,10,3\n4,2,18,10,4\n20,3,14,10,20\n9,0,50,50,9\n11,2,54,50,9\n",
    )
    .unwrap();
    fs::write(
        root.path().join("tables/cells-tracks/table.csv"),
        "track_id,t,x,y\n1,0,10,10\n3,2,10,10\n4,2,18,10\n20,3,14,10\n9,0,50,50\n",
    )
    .unwrap();
    fs::write(
        root.path().join("tables/cells-links/table.csv"),
        "link_id,t,x,y,from_id,to_id,kind\n1,0,10,10,1,2,0\n2,1,12,10,2,3,1\n3,1,12,10,2,4,1\n4,2,10,10,3,20,2\n5,2,18,10,4,20,2\n6,0,50,50,9,11,3\n",
    )
    .unwrap();
    let store = FeatureStore::default();
    let everywhere = [0.0, 100.0, 0.0, 100.0, -1.0, 1.0];
    let gap = store
        .tracking()
        .tracking_trails(
            root.path(),
            "cells",
            2,
            5,
            5,
            everywhere,
            false,
            100,
            Some(&[9]),
            false,
        )
        .unwrap();
    let pieces: Vec<(Option<u8>, Vec<f64>)> = gap
        .segments
        .iter()
        .map(|s| (s.kind, s.points.iter().map(|p| p[0]).collect()))
        .collect();
    assert_eq!(
        pieces,
        [
            (None, vec![0.0]),
            (Some(3), vec![0.0, 2.0]),
            (None, vec![2.0])
        ]
    );
    assert!(gap.events.is_empty());
    // In 3D the 4-voxel gap is dashed: three pieces, the outer two drawn.
    let request = ObjectOverlayRequest {
        t: Some(2),
        trails: Some(newvolim_protocol::TrailOverlay {
            back: 5,
            forward: 0,
            drift: false,
            width_pixels: 2.0,
            max_tracks: 100,
            only: Some(vec![9]),
            any_time: false,
        }),
        ..overlay("cells")
    };
    let set = store
        .overlays()
        .object_markers(root.path(), &[request], [1.0, 1.0, 1.0], 100)
        .unwrap();
    let xs: Vec<[f32; 2]> = set
        .segments
        .iter()
        .map(|s| [s.from_zyx[2], s.to_zyx[2]])
        .collect();
    assert_eq!(xs.len(), 2);
    assert!((xs[0][0] - 50.0).abs() < 1e-4 && (xs[0][1] - 50.0 - 4.0 / 3.0).abs() < 1e-4);
    assert!((xs[1][0] - 50.0 - 8.0 / 3.0).abs() < 1e-4 && (xs[1][1] - 54.0).abs() < 1e-4);

    // From either side of the merge, it is marked once at track 20's first detection.
    for only in [[3u64], [20]] {
        let merge = store
            .tracking()
            .tracking_trails(
                root.path(),
                "cells",
                3,
                1,
                0,
                everywhere,
                false,
                100,
                Some(&only),
                false,
            )
            .unwrap();
        assert!(merge.events.contains(&newvolim_protocol::TrailEvent {
            track: 20,
            kind: 2,
            at: [3.0, 0.0, 10.0, 14.0]
        }));
    }
    // A division outside the time window is not marked.
    let late = store
        .tracking()
        .tracking_trails(
            root.path(),
            "cells",
            3,
            0,
            0,
            everywhere,
            false,
            100,
            Some(&[3]),
            false,
        )
        .unwrap();
    assert!(late.events.iter().all(|event| event.kind != 1));
}

#[test]
fn a_tracking_result_is_recognised_and_its_lineage_answered() {
    let root = tracking_fixture();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    // Tracks and links are lineage, not overlays.
    assert_eq!(
        manifest
            .objects
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>(),
        ["cells"]
    );
    assert_eq!(manifest.tracking.len(), 1);
    let summary = &manifest.tracking[0];
    assert_eq!(
        (summary.tracks, summary.branching_tracks, summary.has_drift),
        (4, 1, true)
    );
    assert_eq!(summary.linker.as_deref(), Some("segment-lap"));

    let track = store
        .tracking()
        .tracking_track(root.path(), "cells", 1)
        .unwrap();
    assert_eq!(
        track.detections.iter().map(|d| d.id).collect::<Vec<_>>(),
        [Some(1), Some(2)]
    );
    assert_eq!(track.children.len(), 2);
    assert_eq!(track.end_reason, Some(3));
    let lineage = store
        .tracking()
        .tracking_lineage(root.path(), "cells", 3, None, None)
        .unwrap();
    assert_eq!(
        lineage
            .tracks
            .iter()
            .map(|t| t.track_id)
            .collect::<Vec<_>>(),
        [1, 3, 4]
    );
    let overview = store
        .tracking()
        .tracking_overview(root.path(), "cells", 1, false, 3, 10)
        .unwrap();
    assert_eq!((overview.len(), overview[0].root), (1, 1));
    let resolved = store
        .tracking()
        .tracking_resolve(root.path(), "cells", 10)
        .unwrap();
    assert_eq!((resolved.track_id, resolved.t), (9, 1));

    // Trails at t=2 over the left half: tracks 3 and 4, each with a connector from 1.
    let left = [0.0, 30.0, 0.0, 30.0, -1.0, 1.0];
    let trails = store
        .tracking()
        .tracking_trails(root.path(), "cells", 2, 5, 0, left, false, 100, None, false)
        .unwrap();
    let tracks: BTreeSet<u64> = trails.segments.iter().map(|s| s.track).collect();
    assert_eq!(tracks, [3, 4].into());
    assert_eq!(
        trails.segments.iter().filter(|s| s.kind == Some(1)).count(),
        2
    );
    // The division shows once, at track 1's last detection (t 1, x 12), in amber.
    assert_eq!(
        trails.events,
        [newvolim_protocol::TrailEvent {
            track: 1,
            kind: 1,
            at: [1.0, 0.0, 10.0, 12.0]
        }]
    );
    // Over the whole window, track 1 (in view only at t 0-1) is drawn too.
    let any_time = store
        .tracking()
        .tracking_trails(root.path(), "cells", 2, 5, 0, left, false, 100, None, true)
        .unwrap();
    let tracks: BTreeSet<u64> = any_time.segments.iter().map(|s| s.track).collect();
    assert_eq!(tracks, [1, 3, 4].into());
    // With drift removal, frame 1's point (x=12, drift 2) moves into frame 2's position
    // (drift 4): x = 12 - 2 + 4 = 14.
    let drifted = store
        .tracking()
        .tracking_trails(root.path(), "cells", 2, 5, 0, left, true, 100, None, false)
        .unwrap();
    assert!(drifted.drift_applied);
    let connector = drifted.segments.iter().find(|s| s.kind.is_some()).unwrap();
    assert_eq!(connector.points[0], [1.0, 0.0, 10.0, 14.0]);
    // Selected tracks only, wherever they are.
    let only = store
        .tracking()
        .tracking_trails(
            root.path(),
            "cells",
            2,
            5,
            0,
            left,
            false,
            100,
            Some(&[9]),
            false,
        )
        .unwrap();
    assert_eq!(only.segments.len(), 1);
    assert_eq!(only.segments[0].points.len(), 3);

    let series = store
        .tracking()
        .tracking_series(root.path(), "cells", &[1, 9], "signal")
        .unwrap();
    assert_eq!(
        series[0].points.iter().map(|p| p.value).collect::<Vec<_>>(),
        [Some(1.0), Some(2.0)]
    );
    let band = store
        .tracking()
        .tracking_band(root.path(), "cells", "signal", 2, left, None, 10)
        .unwrap();
    assert_eq!(band.tracks, 2);
    assert_eq!(
        band.bins.iter().map(|b| (b.t, b.count)).collect::<Vec<_>>(),
        [(2, 2)]
    );

    // A track-level gate: tracks whose signal rises by at least 1.
    let gate = GateDefinition {
        all: vec![GateClause::Track {
            track: TrackGate {
                column: "signal".into(),
                stat: newvolim_protocol::TrackStat::Delta,
                min: 1.0,
                max: 100.0,
            },
        }],
    };
    let data = store.reviews().dataset(root.path()).unwrap();
    let mask = super::review::ReviewFeatures::gate_mask(
        super::review::ReviewFeatures::table(&data, "cells").unwrap(),
        &gate,
    )
    .unwrap();
    assert_eq!(mask, [true, true, false, false, false, false, false]);
    // Without tracking, a track gate is refused.
    let plain = timed_fixture();
    let plain_data = store.reviews().dataset(plain.path()).unwrap();
    assert!(super::review::ReviewFeatures::gate_mask(
        super::review::ReviewFeatures::table(&plain_data, "detections").unwrap(),
        &gate
    )
    .is_err());
}

#[test]
fn lineage_classifications_are_validated_revisioned_and_persisted() {
    let root = tracking_fixture();
    let state = tempfile::tempdir().unwrap();
    let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
    let set = |store: &FeatureStore, revision, daughter, outcome| {
        store.tracking().mutate_lineage_annotations(
            root.path(),
            "cells",
            LineageAnnotationMutation {
                expected_revision: revision,
                change: LineageAnnotationOperation::SetDaughterOutcome {
                    parent_track_id: 1,
                    daughter_track_id: daughter,
                    outcome,
                },
            },
        )
    };
    let first = set(&store, 0, 3, DaughterOutcome::Present).unwrap();
    assert_eq!(first.divisions[&1].outcome, DivisionOutcome::Unreviewed);
    let second = set(&store, 1, 4, DaughterOutcome::Absent).unwrap();
    assert_eq!(second.divisions[&1].outcome, DivisionOutcome::One);
    let conflict = set(&store, 1, 4, DaughterOutcome::Present).unwrap_err();
    assert_eq!(conflict.kind(), super::FeatureMutationErrorKind::Conflict);
    assert_eq!(
        conflict.into_message(),
        "revision conflict: expected 1, current 2"
    );
    assert!(set(&store, 2, 99, DaughterOutcome::Present)
        .unwrap_err()
        .to_string()
        .contains("does not belong"));

    let tagged = store
        .tracking()
        .mutate_lineage_annotations(
            root.path(),
            "cells",
            LineageAnnotationMutation {
                expected_revision: 2,
                change: LineageAnnotationOperation::SetProperty {
                    target: LineagePropertyTarget::Lineage { lineage_id: 1 },
                    key: "phenotype".into(),
                    value: newvolim_protocol::LineagePropertyValue::Category("mixed".into()),
                },
            },
        )
        .unwrap();
    assert_eq!(tagged.revision, 3);
    let overview = store
        .tracking()
        .tracking_overview(root.path(), "cells", 1, false, 3, 10)
        .unwrap();
    assert_eq!((overview[0].annotated_divisions, overview[0].one), (1, 1));
    assert_eq!(
        overview[0].properties["phenotype"],
        newvolim_protocol::LineagePropertyValue::Category("mixed".into())
    );

    let suggested = store
        .tracking()
        .mutate_lineage_annotations(
            root.path(),
            "cells",
            LineageAnnotationMutation {
                expected_revision: 3,
                change: LineageAnnotationOperation::SetDaughterSuggestion {
                    parent_track_id: 1,
                    daughter_track_id: 3,
                    suggestion: newvolim_protocol::DaughterOutcomeSuggestion {
                        outcome: DaughterOutcome::Absent,
                        model: "inheritance-detector".into(),
                        model_revision: Some("sha256:1234".into()),
                        confidence: Some(0.8),
                    },
                },
            },
        )
        .unwrap();
    assert_eq!(
        suggested.divisions[&1].daughters[&3],
        DaughterOutcome::Present,
        "a model suggestion must not overwrite adjudication"
    );
    assert_eq!(
        suggested.divisions[&1].suggestions[&3].outcome,
        DaughterOutcome::Absent
    );

    let reopened = FeatureStore::with_state_root(Some(state.path().to_owned()));
    assert_eq!(
        reopened
            .tracking()
            .lineage_annotations(root.path(), "cells")
            .unwrap(),
        suggested
    );
}

#[test]
fn lineage_properties_validate_and_persist_division_and_link_subjects() {
    let root = tracking_fixture();
    let state = tempfile::tempdir().unwrap();
    let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
    let set = |revision, target, key: &str| {
        store.tracking().mutate_lineage_annotations(
            root.path(),
            "cells",
            LineageAnnotationMutation {
                expected_revision: revision,
                change: LineageAnnotationOperation::SetProperty {
                    target,
                    key: key.into(),
                    value: newvolim_protocol::LineagePropertyValue::Category("reviewed".into()),
                },
            },
        )
    };
    let division = set(
        0,
        LineagePropertyTarget::Division { parent_track_id: 1 },
        "review-state",
    )
    .unwrap();
    assert_eq!(
        division.division_properties[&1]["review-state"],
        newvolim_protocol::LineagePropertyValue::Category("reviewed".into())
    );
    let link = set(
        1,
        LineagePropertyTarget::TrackingLink { link_id: 2 },
        "user:quality",
    )
    .unwrap();
    assert_eq!(
        link.tracking_link_properties[&2]["user:quality"],
        newvolim_protocol::LineagePropertyValue::Category("reviewed".into())
    );
    assert!(set(
        2,
        LineagePropertyTarget::Division { parent_track_id: 9 },
        "user:quality"
    )
    .unwrap_err()
    .to_string()
    .contains("not a division"));
    assert!(set(
        2,
        LineagePropertyTarget::TrackingLink { link_id: 99 },
        "user:quality"
    )
    .unwrap_err()
    .to_string()
    .contains("unknown or edited"));

    let reopened = FeatureStore::with_state_root(Some(state.path().to_owned()));
    assert_eq!(
        reopened
            .tracking()
            .lineage_annotations(root.path(), "cells")
            .unwrap(),
        link
    );
}

#[test]
fn topology_edits_invalidate_unmappable_link_and_division_properties() {
    let root = tracking_fixture();
    let state = tempfile::tempdir().unwrap();
    let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
    for (revision, target) in [
        (0, LineagePropertyTarget::Division { parent_track_id: 1 }),
        (1, LineagePropertyTarget::TrackingLink { link_id: 2 }),
    ] {
        store
            .tracking()
            .mutate_lineage_annotations(
                root.path(),
                "cells",
                LineageAnnotationMutation {
                    expected_revision: revision,
                    change: LineageAnnotationOperation::SetProperty {
                        target,
                        key: "user:review".into(),
                        value: newvolim_protocol::LineagePropertyValue::Boolean(true),
                    },
                },
            )
            .unwrap();
    }
    store
        .tracking()
        .mutate_identity(
            root.path(),
            "cells",
            TrackingEditRequest {
                expected_revision: 0,
                transaction_id: None,
                operation: TrackingEditOperation::Unlink {
                    from: ScopedId::at_time(1, 2),
                    to: ScopedId::at_time(2, 3),
                },
            },
        )
        .unwrap();
    let reconciled = store
        .tracking()
        .lineage_annotations(root.path(), "cells")
        .unwrap();
    assert_eq!(reconciled.revision, 3);
    assert!(reconciled.division_properties.is_empty());
    assert!(reconciled.tracking_link_properties.is_empty());
}

#[test]
fn categorical_marker_colours_are_the_label_palette() {
    // Pinned; `newvolim-ui`'s `hashed_color` asserts the same values.
    assert_eq!(hashed_color(42), [185, 162, 187, 255]);
    assert_eq!(hashed_color(16_777_217), [110, 110, 105, 255]);
    let root = tracking_fixture();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    let track_column = manifest.objects[0]
        .columns
        .iter()
        .position(|c| c.name == "track_id")
        .map(|index| u32::try_from(index).expect("fixture column index fits the wire contract"));
    let request = ObjectOverlayRequest {
        color_by: track_column,
        categorical: true,
        ..overlay("cells")
    };
    let set = store
        .overlays()
        .object_markers(root.path(), &[request], [1.0; 3], 100)
        .unwrap();
    // Categorical object markers and projected label pixels share one domain-aware palette.
    let track_domain = manifest.labels[0]
        .identity_graph
        .as_ref()
        .unwrap()
        .domains
        .iter()
        .find_map(|(domain, description)| {
            (description.role == "track")
                .then(|| super::label_map_adapter::domain_to_engine(domain))
        })
        .unwrap();
    let [r, g, b, _] = hashed_domain_color(&track_domain, 9);
    assert!(set.points.iter().any(|p| p.rgba == [r, g, b, 255]));
}

#[test]
fn trail_overlays_add_faded_track_coloured_3d_segments() {
    let root = tracking_fixture();
    let store = FeatureStore::default();
    let request = ObjectOverlayRequest {
        t: Some(2),
        trails: Some(newvolim_protocol::TrailOverlay {
            back: 5,
            forward: 0,
            drift: false,
            width_pixels: 2.0,
            max_tracks: 100,
            only: None,
            any_time: false,
        }),
        ..overlay("cells")
    };
    let set = store
        .overlays()
        .object_markers(root.path(), &[request.clone()], [0.5, 0.5, 2.0], 100)
        .unwrap();
    // Track 9's two steps, and the division connectors from track 1 into 3 and 4.
    assert_eq!(set.segments.len(), 4);
    let [r, g, b, _] = hashed_color(9);
    let nine: Vec<_> = set
        .segments
        .iter()
        .filter(|s| s.rgba[..3] == [r, g, b])
        .collect();
    assert_eq!(nine.len(), 2);
    // Level-0 voxel (x 52, y 50) at frame 1 scaled into physical ZYX.
    assert!(nine.iter().any(|s| s.to_zyx == [0.0, 25.0, 26.0]));
    // The older step fades more than the one reaching the shown frame.
    let alpha = |to_x: f32| nine.iter().find(|s| s.to_zyx[2] == to_x).unwrap().rgba[3];
    assert!(alpha(26.0) < alpha(27.0));
    // The division is a dot at track 1's last detection (x 12, y 10), after the markers.
    let [r, g, b] = trail_event_color(1);
    let dots: Vec<_> = set
        .points
        .iter()
        .filter(|p| p.rgba[..3] == [r, g, b])
        .collect();
    assert_eq!(dots.len(), 1);
    assert_eq!(dots[0].position_zyx, [0.0, 5.0, 6.0]);
    // No timepoint, no trails.
    let timeless = ObjectOverlayRequest { t: None, ..request };
    let set = store
        .overlays()
        .object_markers(root.path(), &[timeless], [0.5, 0.5, 2.0], 100)
        .unwrap();
    assert!(set.segments.is_empty());
}

#[test]
fn a_table_with_track_id_but_no_tracking_declaration_stays_a_plain_overlay() {
    let root = tracking_fixture();
    fs::remove_file(root.path().join("tracking/cells/tracking-summary.json")).unwrap();
    let manifest = FeatureStore::default()
        .manifests()
        .read(root.path())
        .unwrap();
    assert!(manifest.tracking.is_empty());
    assert_eq!(manifest.objects.len(), 3);
}

#[test]
fn labels_objects_and_atlas_share_exact_coordinates_and_ids() {
    let root = fixture();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    assert_eq!(manifest.labels[0].shape_xyz, [3, 2, 1]);
    assert_eq!(manifest.objects[0].count, 3);
    assert_eq!(manifest.objects[0].identity_column.as_deref(), Some("id"));
    assert_eq!(manifest.tables[0].region.as_deref(), Some("nuclei"));
    assert_eq!(manifest.tables[0].columns[0].range, Some([9.0, 42.0]));
    assert!(manifest.labels[0].has_color_table);
    let picked = store
        .labels()
        .inspect_label(root.path(), "nuclei", 1, 0, 0)
        .unwrap();
    assert_eq!(
        picked.id, 16_777_217,
        "u32 label IDs must not pass through f32"
    );
    assert_eq!(picked.name.as_deref(), Some("Exact region"));
    let queried = store
        .tracking()
        .query_objects(root.path(), "cells", [0.5, 2.5, -0.5, 1.5, -1.0, 1.0], 10)
        .unwrap();
    assert_eq!(queried.total, 2);
    let dense = store
        .tracking()
        .query_objects(root.path(), "cells", [0.5, 2.5, -0.5, 1.5, -1.0, 1.0], 1)
        .unwrap();
    assert!(dense.decimated && !dense.too_dense);
    assert_eq!(dense.total, 2);
    assert!(dense.points.len() <= 1);
    assert_eq!(queried.points[0].values[1], Some(0.25));
    assert_eq!(queried.points[0].id, Some(7));
    let row = store
        .tracking()
        .inspect_object(root.path(), "cells", 0)
        .unwrap();
    assert_eq!(
        row.pointer("/columns/class").and_then(|v| v.as_str()),
        Some("A")
    );
    let counts = store
        .tracking()
        .region_counts(root.path(), "nuclei", "cells")
        .unwrap();
    assert_eq!(
        counts.iter().find(|v| v.id == 16_777_217).map(|v| v.count),
        Some(2)
    );
    assert_eq!(counts.iter().find(|v| v.id == 2).map(|v| v.count), Some(1));
    let png = store
        .labels()
        .label_tile(
            root.path(),
            "nuclei",
            0,
            0,
            0,
            512,
            true,
            None,
            1.0,
            0,
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
}

#[test]
fn review_state_defaults_included_and_persists_exclusion_and_deletion_by_id() {
    let root = fixture();
    let store = FeatureStore::default();
    assert_eq!(
        store
            .reviews()
            .review_summary(root.path(), "cells")
            .unwrap()
            .toggled,
        3
    );
    let changed = store
        .reviews()
        .mutate_review(
            root.path(),
            "cells",
            ReviewMutation {
                expected_revision: 0,
                ids: vec![7],
                entities: Vec::new(),
                operation: ReviewOperation::Exclude,
            },
        )
        .unwrap();
    assert_eq!(
        (changed.revision, changed.toggled, changed.deleted),
        (1, 2, 0)
    );
    let changed = store
        .reviews()
        .mutate_review(
            root.path(),
            "cells",
            ReviewMutation {
                expected_revision: 1,
                ids: vec![8],
                entities: Vec::new(),
                operation: ReviewOperation::Delete,
            },
        )
        .unwrap();
    assert_eq!((changed.toggled, changed.deleted), (1, 1));
    let review_dir = root.path().join("tables/cells/reviews/default");
    assert!(review_dir.join("zarr.json").is_file());
    assert!(review_dir.join("ids/c/0").is_file());
    assert!(review_dir.join("toggled/c/0").is_file());
    assert!(review_dir.join("deleted/c/0").is_file());
    assert!(store
        .reviews()
        .mutate_review(
            root.path(),
            "cells",
            ReviewMutation {
                expected_revision: 0,
                ids: vec![9],
                entities: Vec::new(),
                operation: ReviewOperation::Exclude,
            }
        )
        .unwrap_err()
        .to_string()
        .contains("revision conflict"));
    let reopened = FeatureStore::default();
    let summary = reopened
        .reviews()
        .review_summary(root.path(), "cells")
        .unwrap();
    assert_eq!(
        (summary.revision, summary.toggled, summary.deleted),
        (2, 1, 1)
    );
    let visible = reopened
        .tracking()
        .query_objects(root.path(), "cells", [-1.0, 3.0, -1.0, 3.0, -1.0, 1.0], 10)
        .unwrap();
    assert_eq!(visible.total, 2);
    assert_eq!(
        visible
            .points
            .iter()
            .find(|point| point.id == Some(7))
            .map(|point| point.toggled),
        Some(false)
    );
    let toggled = reopened
        .tracking()
        .query_objects_filtered(
            root.path(),
            "cells",
            [-1.0, 3.0, -1.0, 3.0, -1.0, 1.0],
            10,
            true,
            None,
            true,
            None,
        )
        .unwrap();
    assert_eq!(toggled.total, 1);
    assert_eq!(toggled.points[0].id, Some(9));
}

#[test]
fn toggled_label_tiles_apply_the_same_review_membership_as_markers() {
    let root = fixture();
    fs::create_dir_all(root.path().join("tables/nuclei")).unwrap();
    fs::write(
        root.path().join("tables/nuclei/table.csv"),
        "label_id,x,y\n16777217,1,0\n2,2,1\n",
    )
    .unwrap();
    let store = FeatureStore::default();
    let all = store
        .labels()
        .label_tile(
            root.path(),
            "nuclei",
            0,
            0,
            0,
            512,
            false,
            None,
            1.0,
            0,
            None,
            Some(("nuclei", false, None, None)),
            None,
        )
        .unwrap();
    store
        .reviews()
        .mutate_review(
            root.path(),
            "nuclei",
            ReviewMutation {
                expected_revision: 0,
                ids: vec![2],
                entities: Vec::new(),
                operation: ReviewOperation::Exclude,
            },
        )
        .unwrap();
    let toggled = store
        .labels()
        .label_tile(
            root.path(),
            "nuclei",
            0,
            0,
            0,
            512,
            false,
            None,
            1.0,
            0,
            None,
            Some(("nuclei", true, None, None)),
            None,
        )
        .unwrap();
    assert_ne!(all, toggled);
}

#[test]
fn gates_are_exact_and_can_atomically_replace_the_toggled_population() {
    let root = fixture();
    let store = FeatureStore::default();
    let gate = GateDefinition {
        all: vec![GateClause::Range {
            range: RangeGate {
                column: "score".into(),
                min: 0.4,
                max: 1.0,
            },
        }],
    };
    let plot = store
        .reviews()
        .gate_plot(
            root.path(),
            "cells",
            GatePlotRequest {
                kind: GatePlotKind::Histogram,
                x: "score".into(),
                y: None,
                color: None,
                x_range: None,
                bins: 8,
                gate: gate.clone(),
            },
        )
        .unwrap();
    assert_eq!((plot.total, plot.matching, plot.missing), (3, 2, 0));
    assert_eq!(plot.histogram.iter().map(|bin| bin.count).sum::<u64>(), 3);
    let summary = store
        .reviews()
        .mutate_review_from_gate(
            root.path(),
            "cells",
            GateReviewMutation {
                expected_revision: 0,
                gate: Some(gate),
                gate_token: None,
                operation: GateReviewOperation::Replace,
            },
        )
        .unwrap();
    assert_eq!(summary.toggled, 2);
    let polygon = GateDefinition {
        all: vec![GateClause::Polygon {
            polygon: PolygonGate {
                x: "score".into(),
                y: "score".into(),
                vertices: vec![[0.4, 0.4], [1.0, 0.4], [1.0, 1.0], [0.4, 1.0]],
            },
        }],
    };
    let scatter = store
        .reviews()
        .gate_plot(
            root.path(),
            "cells",
            GatePlotRequest {
                kind: GatePlotKind::Scatter,
                x: "score".into(),
                y: Some("score".into()),
                color: None,
                x_range: None,
                bins: 8,
                gate: polygon,
            },
        )
        .unwrap();
    assert_eq!(scatter.matching, 2);
    assert_eq!(scatter.points.iter().filter(|point| point.gated).count(), 2);
    assert_eq!(scatter.density_size, Some([64, 64]));
    assert_eq!(
        scatter
            .density
            .iter()
            .map(|value| *value as usize)
            .sum::<usize>(),
        3
    );

    for identity_gate in [
        GateDefinition {
            all: vec![GateClause::Range {
                range: RangeGate {
                    column: "id".into(),
                    min: 0.0,
                    max: 10.0,
                },
            }],
        },
        GateDefinition {
            all: vec![GateClause::Polygon {
                polygon: PolygonGate {
                    x: "id".into(),
                    y: "score".into(),
                    vertices: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 1.0]],
                },
            }],
        },
    ] {
        assert!(store
            .reviews()
            .evaluate_gate(
                root.path(),
                "cells",
                GateEvaluateRequest {
                    gate: identity_gate,
                },
            )
            .is_err());
    }

    let evaluated = store
        .reviews()
        .evaluate_gate(
            root.path(),
            "cells",
            GateEvaluateRequest {
                gate: GateDefinition {
                    all: vec![GateClause::Range {
                        range: RangeGate {
                            column: "score".into(),
                            min: 0.4,
                            max: 1.0,
                        },
                    }],
                },
            },
        )
        .unwrap();
    assert_eq!(evaluated.matching, 2);
    let exported = store
        .reviews()
        .export_objects(
            root.path(),
            "cells",
            ExportRequest {
                population: ExportPopulation::Toggled,
                gate: None,
            },
        )
        .unwrap();
    let exported = String::from_utf8(exported).unwrap();
    assert!(exported.contains("_rozt_population,_rozt_review_revision,_rozt_result,_rozt_gate,id"));
    assert_eq!(exported.lines().count(), 3);
    let undone = store
        .reviews()
        .mutate_review(
            root.path(),
            "cells",
            ReviewMutation {
                expected_revision: 1,
                ids: Vec::new(),
                entities: Vec::new(),
                operation: ReviewOperation::Undo,
            },
        )
        .unwrap();
    assert_eq!((undone.toggled, undone.can_undo), (3, false));
    let evaluated = store
        .reviews()
        .evaluate_gate(
            root.path(),
            "cells",
            GateEvaluateRequest {
                gate: GateDefinition {
                    all: vec![GateClause::Range {
                        range: RangeGate {
                            column: "score".into(),
                            min: 0.4,
                            max: 1.0,
                        },
                    }],
                },
            },
        )
        .unwrap();
    let applied = store
        .reviews()
        .mutate_review_from_gate(
            root.path(),
            "cells",
            GateReviewMutation {
                expected_revision: 2,
                gate: None,
                gate_token: Some(evaluated.gate_token.clone()),
                operation: GateReviewOperation::Replace,
            },
        )
        .unwrap();
    assert_eq!((applied.revision, applied.toggled), (3, 2));
    assert!(store
        .reviews()
        .mutate_review_from_gate(
            root.path(),
            "cells",
            GateReviewMutation {
                expected_revision: 2,
                gate: None,
                gate_token: Some(evaluated.gate_token),
                operation: GateReviewOperation::Replace,
            },
        )
        .unwrap_err()
        .to_string()
        .contains("revision conflict"));
}

#[test]
fn tracking_gates_reject_the_detection_identity_column() {
    let root = timed_fixture();
    let store = FeatureStore::default();
    let result = store.reviews().evaluate_gate(
        root.path(),
        "detections",
        GateEvaluateRequest {
            gate: GateDefinition {
                all: vec![GateClause::Track {
                    track: newvolim_protocol::TrackGate {
                        column: "detection_id".into(),
                        stat: newvolim_protocol::TrackStat::Mean,
                        min: 0.0,
                        max: 1_000.0,
                    },
                }],
            },
        },
    );
    assert!(result.is_err_and(|message| message.contains("identity column")));
}

#[test]
fn scatter_plot_can_return_a_numeric_color_variable() {
    let root = fixture();
    let plot = FeatureStore::default()
        .reviews()
        .gate_plot(
            root.path(),
            "cells",
            GatePlotRequest {
                kind: GatePlotKind::Scatter,
                x: "id".into(),
                y: Some("score".into()),
                color: Some("score".into()),
                x_range: None,
                bins: 8,
                gate: GateDefinition::default(),
            },
        )
        .unwrap();
    assert_eq!(plot.color_range, Some([0.25, 0.9]));
    let mut colors = plot
        .points
        .iter()
        .filter_map(|point| point.color_value)
        .collect::<Vec<_>>();
    colors.sort_by(f64::total_cmp);
    assert_eq!(colors, vec![0.25, 0.5, 0.9]);
}

#[test]
fn segmentation_trash_moves_both_groups_and_restore_rediscovers_them() {
    let root = fixture();
    fs::rename(
        root.path().join("tables/cells"),
        root.path().join("tables/nuclei"),
    )
    .unwrap();
    let store = FeatureStore::default();
    let before = store.manifests().read(root.path()).unwrap();
    assert!(before
        .segmentations
        .iter()
        .any(|item| { item.name == "nuclei" && item.label.is_some() && item.objects.is_some() }));

    let trashed = store
        .trash()
        .trash_segmentation(root.path(), "nuclei")
        .unwrap();
    assert!(trashed.labels && trashed.objects);
    assert!(!root.path().join("labels/nuclei").exists());
    assert!(!root.path().join("tables/nuclei").exists());
    let after = store.manifests().read(root.path()).unwrap();
    assert!(!after.segmentations.iter().any(|item| item.name == "nuclei"));
    assert_eq!(
        store.trash().trash_entries(root.path()).unwrap(),
        vec![trashed.clone()]
    );

    let restored = store
        .trash()
        .restore_segmentation(root.path(), &trashed.id)
        .unwrap();
    assert_eq!(restored, trashed);
    assert!(root.path().join("labels/nuclei").exists());
    assert!(root.path().join("tables/nuclei").exists());
    assert!(store.trash().trash_entries(root.path()).unwrap().is_empty());
    let manifest = store.manifests().read(root.path()).unwrap();
    assert!(manifest
        .segmentations
        .iter()
        .any(|item| { item.name == "nuclei" && item.label.is_some() && item.objects.is_some() }));
}

#[test]
fn explicit_segmentation_metadata_pairs_differently_named_groups_and_trashes_together() {
    let root = fixture();
    fs::write(
        root.path().join("tables/cells/.zattrs"),
        r#"{"segmentation_result":{"version":1,"id":"paired","labels":"../../labels/nuclei","objects":"../../tables/cells","identity":"id","label_value":"id"}}"#,
    )
    .unwrap();
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    let paired = manifest
        .segmentations
        .iter()
        .find(|result| result.name == "paired")
        .unwrap();
    assert_eq!(paired.label.as_deref(), Some("nuclei"));
    assert_eq!(paired.objects.as_deref(), Some("cells"));

    let trashed = store
        .trash()
        .trash_segmentation(root.path(), "paired")
        .unwrap();
    assert_eq!(trashed.label_name.as_deref(), Some("nuclei"));
    assert_eq!(trashed.object_name.as_deref(), Some("cells"));
    assert!(!root.path().join("labels/nuclei").exists());
    assert!(!root.path().join("tables/cells").exists());
    store
        .trash()
        .restore_segmentation(root.path(), &trashed.id)
        .unwrap();
    assert!(root.path().join("labels/nuclei").exists());
    assert!(root.path().join("tables/cells").exists());
}

#[test]
fn numeric_csv_uses_a_validated_columnar_cache() {
    let root = tempfile::tempdir().unwrap();
    let csv = root.path().join("table.csv");
    fs::write(
        &csv,
        "label_id,centroid_y,centroid_x,area\n1,10,20,4.5\n2,11,21,8.5\n",
    )
    .unwrap();
    let first = read_csv_table(&csv, "cells".into()).unwrap();
    let cache = csv.with_extension("rozt-object-cache");
    assert!(cache.is_file());
    let cached = read_object_cache(&cache, &csv, "cells".into()).unwrap();
    assert_eq!(cached.positions, first.positions);
    assert_eq!(cached.grid.offsets, first.grid.offsets);
    assert_eq!(cached.grid.rows, first.grid.rows);
    assert_eq!(cached.summary().columns[1].range, Some([4.5, 8.5]));

    fs::write(&csv, "label_id,centroid_y,centroid_x,area\n1,10,20,4.5\n").unwrap();
    assert!(read_object_cache(&cache, &csv, "cells".into()).is_err());
    assert_eq!(
        read_csv_table(&csv, "cells".into())
            .unwrap()
            .positions
            .len(),
        1
    );
}

#[test]
fn csv_and_binary_cache_preserve_uint64_object_ids_exactly() {
    let root = tempfile::tempdir().unwrap();
    let csv = root.path().join("table.csv");
    fs::write(
        &csv,
        "label_id,x,y,area\n18446744073709551614,20,10,4.5\n9007199254740993,21,11,8.5\n",
    )
    .unwrap();
    let first = read_csv_table(&csv, "large".into()).unwrap();
    assert_eq!(
        first.ids.as_deref(),
        Some(&[18_446_744_073_709_551_614, 9_007_199_254_740_993][..])
    );
    let cached = read_csv_table(&csv, "large".into()).unwrap();
    assert_eq!(cached.ids, first.ids);
    assert_eq!(cached.rows_by_id[&9_007_199_254_740_993], 1);
}

#[test]
fn source_toggle_and_delete_columns_are_defaults_overridden_by_review_state() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("tables/cells")).unwrap();
    fs::write(
        root.path().join("tables/cells/table.csv"),
        "id,x,y,toggled,deleted\n1,0,0,0,0\n2,1,1,1,1\n3,2,2,1,0\n",
    )
    .unwrap();
    let store = FeatureStore::default();
    let summary = store
        .reviews()
        .review_summary(root.path(), "cells")
        .unwrap();
    assert_eq!((summary.total, summary.toggled, summary.deleted), (3, 1, 1));
    let visible = store
        .tracking()
        .query_objects_filtered(
            root.path(),
            "cells",
            [-1.0, 3.0, -1.0, 3.0, -1.0, 1.0],
            10,
            true,
            None,
            true,
            None,
        )
        .unwrap();
    assert_eq!(
        visible
            .points
            .iter()
            .map(|point| point.id)
            .collect::<Vec<_>>(),
        vec![Some(3)]
    );
    let included = store
        .reviews()
        .mutate_review(
            root.path(),
            "cells",
            ReviewMutation {
                expected_revision: 0,
                ids: vec![1],
                entities: Vec::new(),
                operation: ReviewOperation::Include,
            },
        )
        .unwrap();
    assert_eq!(included.toggled, 2);
    let restored = store
        .reviews()
        .mutate_review(
            root.path(),
            "cells",
            ReviewMutation {
                expected_revision: 1,
                ids: vec![2],
                entities: Vec::new(),
                operation: ReviewOperation::Restore,
            },
        )
        .unwrap();
    assert_eq!((restored.toggled, restored.deleted), (3, 0));
    let reopened = FeatureStore::default()
        .reviews()
        .review_summary(root.path(), "cells")
        .unwrap();
    assert_eq!((reopened.toggled, reopened.deleted), (3, 0));
}

#[test]
fn decimation_is_quantized_nested_deterministic_and_unbiased() {
    assert_eq!(decimation_threshold(10, 10), None);
    assert_eq!(decimation_threshold(10, 0), Some(0));
    // Small changes in the total keep the threshold; larger budgets select supersets.
    assert_eq!(
        decimation_threshold(700_000, 250_000),
        decimation_threshold(701_000, 250_000)
    );
    let a = decimation_threshold(1_000_000, 100_000).unwrap();
    let b = decimation_threshold(1_000_000, 250_000).unwrap();
    assert!(a < b);
    let n = 500_000_u64;
    for budget in [1_000_usize, 100_000, 250_000] {
        let threshold = decimation_threshold(n as usize, budget).unwrap();
        let kept = (0..n)
            .filter(|id| splitmix64(*id) < threshold)
            .collect::<Vec<_>>();
        assert!(
            (kept.len() as f64) >= 0.8 * budget as f64
                && (kept.len() as f64) <= 1.02 * budget as f64,
            "budget {budget} kept {}",
            kept.len()
        );
        // Identity order is unrelated to space: a position derived from the ID (a raster
        // over 1000 columns, rows following) keeps its mean and spread.
        let mean_x = kept.iter().map(|id| (id % 1000) as f64).sum::<f64>() / kept.len() as f64;
        let mean_y = kept.iter().map(|id| (id / 1000) as f64).sum::<f64>() / kept.len() as f64;
        assert!(
            (mean_x - 499.5).abs() < 20.0,
            "budget {budget}: mean x {mean_x}"
        );
        assert!(
            (mean_y - 249.5).abs() < 10.0,
            "budget {budget}: mean y {mean_y}"
        );
    }
}

fn marker_fixture(rows: usize) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("tables/cells")).unwrap();
    let mut csv = String::from("label_id,x,y,z,size,score\n");
    for row in 0..rows {
        let id = row as u64 * 3 + 11;
        csv.push_str(&format!(
            "{id},{},{},{}.25,{},{}\n",
            row % 40,
            (row / 40) % 25,
            row / 1000,
            1 + row % 8,
            row % 2
        ));
    }
    fs::write(root.path().join("tables/cells/table.csv"), csv).unwrap();
    root
}

fn overlay(name: &str) -> ObjectOverlayRequest {
    ObjectOverlayRequest {
        name: name.into(),
        color: [10, 20, 30],
        opacity: 1.0,
        bounds: [-1.0, 1e9, -1.0, 1e9, -1.0, 1e9],
        toggled_only: false,
        selected_id: None,
        gate: None,
        color_by: None,
        color_range: None,
        size_by: None,
        radius_pixels: Some(2.5),
        t: None,
        categorical: false,
        trails: None,
    }
}

#[test]
fn iss_gene_groups_filter_object_queries_and_markers() {
    let root = fixture();
    let spots = root.path().join("tables/iss_spots");
    fs::create_dir_all(&spots).unwrap();
    fs::write(
        spots.join("table.csv"),
        concat!(
            "detection_id,x,y,gene_id,gene,confidence\n",
            "1,1,1,0,Unassigned,0.2\n",
            "2,2,1,7,Gad1,0.3\n",
            "3,3,1,7,Gad1,0.4\n",
            "4,4,1,13,Snap25,0.9\n",
            "5,5,1,,Unknown,0.8\n",
        ),
    )
    .unwrap();
    let store = FeatureStore::default();
    let dataset = store.reviews().dataset(root.path()).unwrap();
    let table = super::review::ReviewFeatures::table(&dataset, "iss_spots").unwrap();
    let summary = serde_json::to_value(table.summary()).unwrap();
    assert_eq!(
        summary["geneGroups"],
        serde_json::json!([
            {"id":0,"name":"Unassigned","count":1},
            {"id":7,"name":"Gad1","count":2},
            {"id":13,"name":"Snap25","count":1},
        ])
    );
    let categories = store.tracking().object_categories(root.path(), "iss_spots",
        newvolim_protocol::CategorySearch { field: "gene".into(), search: "GAD".into() }).unwrap();
    assert_eq!(categories, vec![newvolim_protocol::CategoryValue { value: "Gad1".into(), count: 2 }]);
    let include: GateDefinition = serde_json::from_value(serde_json::json!({
        "all":[{"categories":{"column":"gene","included":["Gad1","Unknown"]}}]
    })).unwrap();
    let mut included = overlay("iss_spots");
    included.gate = Some(include);
    included.color_by = Some(table.columns.iter().position(|(name, _)| name == "gene").unwrap() as u32);
    included.categorical = true;
    let points = store.tracking().query_objects_filtered(root.path(), "iss_spots", included.bounds,
        100, false, included.gate.as_ref(), true, None).unwrap();
    assert_eq!(points.total, 3);
    let gene = included.color_by.unwrap() as usize;
    assert!(points.points.iter().all(|point| point.values[gene].is_some()));
    let rendered = store.overlays().object_markers(root.path(), &[included], [1.0; 3], 100).unwrap();
    assert_eq!(rendered.layers[0].total, 3);

    let cells = super::review::ReviewFeatures::table(&dataset, "cells").unwrap();
    assert!(serde_json::to_value(cells.summary())
        .unwrap()
        .get("geneGroups")
        .is_none());
    let gate: GateDefinition = serde_json::from_value(serde_json::json!({
        "all":[{"categories":{"column":"gene_id","excluded":[0,7]}}]
    }))
    .unwrap();

    let mut request = overlay("iss_spots");
    let result = store
        .tracking()
        .query_objects_filtered(
            root.path(),
            "iss_spots",
            request.bounds,
            100,
            false,
            Some(&gate),
            true,
            None,
        )
        .unwrap();
    assert_eq!(result.total, 2);
    assert!(result.points.iter().all(|point| point.x >= 4.0));

    request.gate = Some(gate.clone());
    let markers = store
        .overlays()
        .object_markers(root.path(), &[request], [1.0; 3], 100)
        .unwrap();
    assert_eq!(markers.layers[0].total, 2);
    assert_eq!(markers.points.len(), 2);
    assert!(markers
        .points
        .iter()
        .all(|point| point.position_zyx[2] >= 4.0));

    let mut gate = gate;
    gate.all.push(GateClause::Range {
        range: newvolim_protocol::RangeGate {
            column: "confidence".into(),
            min: 0.85,
            max: 1.0,
        },
    });
    let mask = super::review::ReviewFeatures::gate_mask(table, &gate).unwrap();
    assert_eq!(mask, vec![false, false, false, true, false]);
}

#[test]
fn object_markers_cover_the_table_and_decimate_deterministically_to_the_budget() {
    let root = marker_fixture(3_000);
    let store = FeatureStore::default();
    let spacing = [0.5, 0.5, 2.0];
    let all = store
        .overlays()
        .object_markers(root.path(), &[overlay("cells")], spacing, 10_000)
        .unwrap();
    assert_eq!(all.layers[0].total, 3_000);
    assert_eq!(all.points.len(), 3_000);
    // Full float Z, scaled by spacing into Palace-local ZYX.
    let first = all.points[0];
    assert_eq!(first.position_zyx, [0.25 * 2.0, 0.0, 0.0]);
    assert_eq!((first.radius_world, first.radius_pixels), (0.0, 2.5));
    assert_eq!(first.rgba, [10, 20, 30, 255]);

    let sampled = store
        .overlays()
        .object_markers(root.path(), &[overlay("cells")], spacing, 300)
        .unwrap();
    assert_eq!(sampled.layers[0].total, 3_000);
    assert!(
        (240..=300).contains(&sampled.points.len()),
        "{}",
        sampled.points.len()
    );
    assert_eq!(sampled.layers[0].shown as usize, sampled.points.len());
    let again = store
        .overlays()
        .object_markers(root.path(), &[overlay("cells")], spacing, 300)
        .unwrap();
    assert_eq!(sampled, again);
    // Unbiased in Z: the table's planes 0..=2 each hold a third of the rows.
    let low = sampled
        .points
        .iter()
        .filter(|point| point.position_zyx[0] < 2.0)
        .count() as f64;
    assert!((low / sampled.points.len() as f64 - 1.0 / 3.0).abs() < 0.1);

    // A gate narrows the population before decimation; size_by turns voxel counts into
    // physical sphere radii.
    let mut gated = overlay("cells");
    gated.gate = Some(
        serde_json::from_str(r#"{"all":[{"range":{"column":"score","min":0.5,"max":1.5}}]}"#)
            .unwrap(),
    );
    gated.size_by = Some(1); // columns: label_id, size, score (coordinates excluded)
    let gated = store
        .overlays()
        .object_markers(root.path(), &[gated], spacing, 10_000)
        .unwrap();
    assert_eq!(gated.layers[0].total, 1_500);
    // Odd rows pass the gate; their sizes are 2, 4, 6 and 8 voxels.
    let voxel = 0.5 * 0.5 * 2.0;
    let radius = |count: f64| (3.0 * count * voxel / (4.0 * std::f64::consts::PI)).cbrt() as f32;
    for point in &gated.points {
        assert!(
            [2.0, 4.0, 6.0, 8.0]
                .iter()
                .any(|count| (point.radius_world - radius(*count)).abs() < 1e-6),
            "{}",
            point.radius_world
        );
        assert!(point.radius_pixels <= 1.0);
    }
}

#[test]
fn object_markers_can_isolate_one_typed_identity_before_decimation() {
    let root = marker_fixture(3_000);
    let store = FeatureStore::default();
    let mut request = overlay("cells");
    // marker_fixture assigns row 123 the stable identity 123 * 3 + 11.
    request.selected_id = Some(380);
    let selected = store
        .overlays()
        .object_markers(root.path(), &[request], [1.0; 3], 1)
        .unwrap();
    assert_eq!(selected.layers[0].total, 1);
    assert_eq!(selected.points.len(), 1);
    assert_eq!(selected.points[0].position_zyx, [0.25, 3.0, 3.0]);
}

#[test]
fn selected_label_surface_uses_the_segment_map_and_physical_coordinates() {
    let root = segment_map_fixture(true);
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    let identities = manifest.labels[0].identity_graph.as_ref().unwrap();
    let engine_identities = super::label_map_adapter::metadata_to_engine(identities);
    let path = IdentityGraph::new(engine_identities.clone())
        .unwrap()
        .path(
            &engine_identities.stored_domain,
            &engine_identities.default_display_domain,
        )
        .unwrap();
    assert_eq!(path.relations.len(), 1);
    assert_eq!(
        engine_identities.relations[path.relations[0]].kind,
        EngineRelationKind::Partition
    );
    let selected = store
        .overlays()
        .scene_markers(
            root.path(),
            &[],
            &[SelectedLabel3dRequest {
                name: "frag".into(),
                all: false,
                selections: vec![
                    newvolim_protocol::SelectedLabel3dSelection {
                        id: 10,
                        entity: None,
                        color: None,
                        identity_generation: None,
                    },
                    newvolim_protocol::SelectedLabel3dSelection {
                        id: 20,
                        entity: None,
                        color: Some([1, 2, 3]),
                        identity_generation: None,
                    },
                ],
                color_domain: None,
                shaded: false,
                opacity: 220.0 / 255.0,
                surface_only: true,
                exclude_volume_boundary: false,
                t: 0,
                segment_map_revision: Some(0),
            }],
            [2.0, 3.0, 5.0],
            50_000,
        )
        .unwrap();
    // Segments 10 and 20 share one categorical volume, rather than scanning and ray casting
    // the label volume once per selected identity. Segment 10 is fragments 1+2 (18 voxels)
    // and segment 20 is fragment 3 (3 voxels).
    assert!(selected.points.is_empty());
    assert_eq!(selected.masks.len(), 1);
    let mask = &selected.masks[0];
    assert_eq!(
        &mask.rgba[..3],
        &hashed_domain_color(&engine_identities.default_display_domain, 10)[..3],
        "the default 3D mask colour matches the label identity colour"
    );
    assert_eq!(mask.dimensions_xyz, [6, 4, 1]);
    assert_eq!(mask.voxel_size_xyz, [2.0, 3.0, 5.0]);
    assert_eq!(
        mask.palette_indices
            .iter()
            .filter(|index| **index != 0)
            .count(),
        21
    );
    assert_eq!(mask.palette.len(), 2);
    assert_eq!(mask.palette[1], [1, 2, 3, 220]);
    assert_eq!(mask.rgba[3], 220);
    assert!(mask.surface_only);
    assert!(!mask.shaded);

    let all = store
        .overlays()
        .scene_markers(
            root.path(),
            &[],
            &[SelectedLabel3dRequest {
                name: "frag".into(),
                all: true,
                selections: Vec::new(),
                color_domain: None,
                shaded: true,
                opacity: 0.65,
                surface_only: false,
                exclude_volume_boundary: false,
                t: 0,
                segment_map_revision: Some(0),
            }],
            [2.0, 3.0, 5.0],
            50_000,
        )
        .unwrap();
    assert_eq!(all.masks.len(), 1);
    assert!(!all.masks[0].palette.is_empty());
    assert!(all.masks[0].palette_indices.iter().any(|index| *index != 0));
    assert_eq!(all.masks[0].palette[0][3], 166);

    let shaded = store
        .overlays()
        .scene_markers(
            root.path(),
            &[],
            &[SelectedLabel3dRequest {
                name: "frag".into(),
                all: false,
                selections: vec![
                    newvolim_protocol::SelectedLabel3dSelection {
                        id: 10,
                        entity: None,
                        color: Some([0, 229, 255]),
                        identity_generation: None,
                    },
                    newvolim_protocol::SelectedLabel3dSelection {
                        id: 20,
                        entity: None,
                        color: Some([1, 2, 3]),
                        identity_generation: None,
                    },
                ],
                color_domain: None,
                shaded: true,
                opacity: 220.0 / 255.0,
                surface_only: true,
                exclude_volume_boundary: false,
                t: 0,
                segment_map_revision: Some(0),
            }],
            [2.0, 3.0, 5.0],
            50_000,
        )
        .unwrap();
    assert_eq!(shaded.masks[0].palette_indices, mask.palette_indices);
    assert!(shaded.masks[0].shaded);
}

#[test]
fn physical_coordinate_tables_are_converted_to_level_zero_voxels() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("zarr.json"),
        r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[2.0,0.5,0.25]},{"type":"translation","translation":[10.0,0.0,1.0]}]}]}]}}}"#,
    )
    .unwrap();
    for (name, header, row) in [
        ("vox", "label_id,x,y,z", "1,8,6,3"),
        ("um", "label_id,x_um,y_um,z_um", "1,3,3,16"),
        (
            "unrecognized",
            "label_id,centroid_x_micrometer,y,z",
            "1,3,6,3",
        ),
    ] {
        fs::create_dir_all(root.path().join("tables").join(name)).unwrap();
        fs::write(
            root.path().join("tables").join(name).join("table.csv"),
            format!("{header}\n{row}\n"),
        )
        .unwrap();
    }
    let store = FeatureStore::default();
    let point = |name: &str| {
        let result = store
            .tracking()
            .query_objects(root.path(), name, [-1e9, 1e9, -1e9, 1e9, -1e9, 1e9], 10)
            .unwrap();
        let p = &result.points[0];
        [p.x, p.y, p.z]
    };
    // Voxel tables are untouched.
    assert_eq!(point("vox"), [8.0, 6.0, 3.0]);
    // (3 µm − 1) / 0.25 = 8, (3 − 0) / 0.5 = 6, (16 − 10) / 2 = 3.
    assert_eq!(point("um"), [8.0, 6.0, 3.0]);
    assert_eq!(
        physical_column_unit("centroid_x_micrometer"),
        Some("micrometer")
    );
    assert_eq!(physical_column_unit("x"), None);
    assert_eq!(length_unit_meters("µm"), Some(1e-6));
    assert_eq!(length_unit_meters("nanometer"), Some(1e-9));
    assert_eq!(length_unit_meters("count"), None);
    // A table whose x column is not a recognized coordinate name is not an object table.
    assert!(store
        .manifests()
        .read(root.path())
        .unwrap()
        .objects
        .iter()
        .all(|table| table.name != "unrecognized"));
}

fn publish_measurement_fixture(root: &std::path::Path, csv: &str) -> std::path::PathBuf {
    let array = root.join("labels/cells/0");
    fs::create_dir_all(&array).unwrap();
    fs::write(array.join("zarr.json"), b"mask revision one").unwrap();
    let table = root.join("tables/fluorescence");
    fs::create_dir_all(&table).unwrap();
    let descriptor = serde_json::json!({"label":"Green total", "unit":"camera count", "source":"Green", "statistic":"sum", "producer":"test"});
    fs::write(
        table.join(".zattrs"),
        serde_json::to_vec(&serde_json::json!({
            "rozt_features": {"version":1, "objects":"cells", "identityColumn":"detection_id",
                "masks":"labels/cells/0", "masksSha256":super::measured_features::mask_digest(&array).unwrap(),
                "columns":{"green_sum":descriptor,"all_missing":descriptor}}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(table.join("table.csv"), csv).unwrap();
    fs::write(
        root.join("tables/cells/.zattrs"),
        r#"{"region":{"path":"../../labels/cells"}}"#,
    )
    .unwrap();
    array
}

#[test]
fn joins_exact_ids_keeps_zero_and_null_and_only_published_features() {
    let root = tracking_fixture();
    publish_measurement_fixture(
        root.path(),
        "detection_id,green_sum,all_missing\n2,7,\n1,0,\n",
    );
    let store = FeatureStore::default();
    let manifest = store.manifests().read(root.path()).unwrap();
    let columns = &manifest
        .objects
        .iter()
        .find(|object| object.name == "cells")
        .unwrap()
        .columns;
    assert!(columns
        .iter()
        .any(|column| column.name == "fluorescence::all_missing" && column.range.is_none()));
    assert!(!columns
        .iter()
        .any(|column| column.name.contains("phase_intensity")));
    assert_eq!(
        columns
            .iter()
            .find(|column| column.name == "fluorescence::green_sum")
            .unwrap()
            .feature
            .as_ref()
            .unwrap()
            .label,
        "Green total"
    );
    let lines = store
        .tracking()
        .tracking_series(root.path(), "cells", &[1, 3], "fluorescence::green_sum")
        .unwrap();
    assert_eq!(
        lines[0]
            .points
            .iter()
            .map(|point| point.value)
            .collect::<Vec<_>>(),
        vec![Some(0.0), Some(7.0)]
    );
    assert!(lines[1].points.iter().all(|point| point.value.is_none()));
}

#[test]
fn rejects_duplicate_ids_and_stale_masks() {
    let root = tracking_fixture();
    let array = publish_measurement_fixture(
        root.path(),
        "detection_id,green_sum,all_missing\n1,2,\n1,3,\n",
    );
    assert!(FeatureStore::default()
        .manifests()
        .read(root.path())
        .unwrap_err()
        .contains("duplicate measurement"));
    fs::write(
        root.path().join("tables/fluorescence/table.csv"),
        "detection_id,green_sum,all_missing\n1,2,\n",
    )
    .unwrap();
    fs::write(array.join("chunk"), b"changed masks").unwrap();
    assert!(FeatureStore::default()
        .manifests()
        .read(root.path())
        .unwrap_err()
        .contains("mask revision differs"));
}
