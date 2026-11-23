//! Dataset-scoped editable annotation storage.

mod anndata;
pub(crate) mod interchange;
pub(crate) mod layer;
pub(crate) mod model;
pub(crate) mod owner;
mod persistence;
mod roi;
mod roi_model;
mod state;

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, fs, path::Path, sync::Arc};

    use super::{
        interchange::qupath_geojson,
        layer::AnnotationLayer,
        owner::AnnotationStore,
        persistence::load_dataset,
        roi::{roi_backend, roi_row_to_annotation, RoiScale},
        roi_model::RoiRow,
    };
    use newvolim_portable::session::LocalSession;
    use newvolim_protocol::{
        properties::ports::{PropertyMutationPort, PropertySubjectAdapter},
        AnnotationLayerKind, LandmarkCoordinateSystem, PropertyAssignment, PropertyKey,
        PropertyPatch, PropertyPatchOperation, PropertyValue,
    };
    use newvolim_scene::authoring::{Annotation, Geometry, Plane};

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
    fn annotation_property_mutation_is_atomic_revisioned_and_invalidated_by_identity_changes() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "sample",
                root.path(),
                "cells".into(),
                AnnotationLayerKind::Annotation,
                "image-rev-1".into(),
                None,
            )
            .unwrap();
        let annotation = store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.add(Annotation::default())
            })
            .unwrap();
        let current = store.layers("sample", root.path()).unwrap().remove(0);
        let patch = PropertyPatch {
            scope: current.property_scope().unwrap(),
            subject: annotation.property_subject(),
            operations: vec![PropertyPatchOperation::Set {
                assignment: PropertyAssignment {
                    key: PropertyKey::new("user:phenotype").unwrap(),
                    value: PropertyValue::Category("mitotic".into()),
                    provenance: None,
                },
            }],
        };
        let port = store.annotation_property_mutation("sample", root.path(), layer.id);
        let before_rejected =
            serde_json::to_vec(&store.layers("sample", root.path()).unwrap().remove(0)).unwrap();
        let conflict = port
            .patch_properties(current.property_revision + 99, patch.clone())
            .unwrap_err();
        assert_eq!(
            conflict.kind(),
            super::owner::AnnotationPropertyMutationErrorKind::Conflict
        );
        assert_eq!(
            conflict.to_string(),
            format!(
                "annotation property revision conflict: expected {}, current {}",
                current.property_revision + 99,
                current.property_revision
            )
        );
        let after_rejected =
            serde_json::to_vec(&store.layers("sample", root.path()).unwrap().remove(0)).unwrap();
        assert_eq!(after_rejected, before_rejected);
        let mut invalid_scope = patch.clone();
        invalid_scope.scope.source_revision = "another-image-revision".into();
        assert!(port
            .patch_properties(current.property_revision, invalid_scope)
            .unwrap_err()
            .to_string()
            .contains("scope"));
        assert_eq!(
            serde_json::to_vec(&store.layers("sample", root.path()).unwrap().remove(0)).unwrap(),
            before_rejected
        );
        let receipt = port
            .patch_properties(current.property_revision, patch.clone())
            .unwrap();
        assert!(receipt.changed);
        assert_eq!(receipt.revision, current.property_revision + 1);
        assert!(port
            .patch_properties(current.property_revision, patch.clone())
            .unwrap_err()
            .to_string()
            .contains("revision conflict"));
        let no_op = port.patch_properties(receipt.revision, patch).unwrap();
        assert!(!no_op.changed);
        assert_eq!(no_op.revision, receipt.revision);

        store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.remove(annotation.id)
            })
            .unwrap();
        assert!(port
            .patch_properties(
                receipt.revision,
                PropertyPatch {
                    scope: current.property_scope().unwrap(),
                    subject: annotation.property_subject(),
                    operations: vec![PropertyPatchOperation::Remove {
                        key: PropertyKey::new("user:phenotype").unwrap(),
                    }],
                },
            )
            .unwrap_err()
            .to_string()
            .contains("revision conflict"));
    }

    #[test]
    fn no_op_property_patch_does_not_persist_effective_identity_into_a_legacy_layer() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let store = AnnotationStore::default();
        let layer = store
            .create(
                "sample",
                root.path(),
                "legacy".into(),
                AnnotationLayerKind::Annotation,
                "placeholder".into(),
                None,
            )
            .unwrap();
        let annotation = store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.add(Annotation::default())
            })
            .unwrap();
        store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.dataset_id.clear();
                layer.source_revision.clear();
                Ok(())
            })
            .unwrap();
        let before = store.layers("sample", root.path()).unwrap().remove(0);
        let effective_revision = store.authority.revision_for("sample", root.path()).unwrap();
        let receipt = store
            .annotation_property_mutation("sample", root.path(), layer.id)
            .patch_properties(
                before.property_revision,
                PropertyPatch {
                    scope: newvolim_protocol::PropertyScope {
                        dataset_id: newvolim_protocol::DatasetId("sample".into()),
                        publication: None,
                        source_id: newvolim_protocol::PropertySourceId::new(format!(
                            "annotation-layer:{}",
                            layer.id
                        ))
                        .unwrap(),
                        source_revision: effective_revision,
                    },
                    subject: annotation.property_subject(),
                    operations: vec![PropertyPatchOperation::Remove {
                        key: PropertyKey::new("user:absent").unwrap(),
                    }],
                },
            )
            .unwrap();
        assert!(!receipt.changed);
        let after = store.layers("sample", root.path()).unwrap().remove(0);
        assert_eq!(
            serde_json::to_vec(&after).unwrap(),
            serde_json::to_vec(&before).unwrap()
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
    fn box3d_persistence_keeps_fractional_xyz_and_source_binding() {
        use newvolim_protocol::{AnnotationSemantic,Box3dData};
        let root=tempfile::tempdir().unwrap();
        fs::write(root.path().join(".zgroup"),r#"{"zarr_format":2}"#).unwrap();
        let store=AnnotationStore::default();
        let layer=store.create("sample",root.path(),"boxes".into(),AnnotationLayerKind::Annotation,"rev-1".into(),None).unwrap();
        let bounds=Box3dData{dataset_id:"sample".into(),source_revision:"rev-1".into(),min:[1.25,2.5,3.75],max:[10.5,20.25,30.125]};
        let item=Annotation{geometry:newvolim_scene::authoring::Geometry::rect(1.25,2.5,10.5,20.25),semantic:Some(AnnotationSemantic::Box3d(bounds.clone())),name:Some("region".into()),..Default::default()};
        let saved=store.edit("sample",root.path(),layer.id,|l|l.add(item.clone())).unwrap();
        store.save("sample",root.path(),layer.id).unwrap();
        let reopened=AnnotationStore::default().layers("sample",root.path()).unwrap();
        assert_eq!(reopened[0].annotations[0].semantic,saved.semantic);
        let mut wrong=item.clone();if let Some(AnnotationSemantic::Box3d(b))=&mut wrong.semantic {b.dataset_id="other".into();}
        assert!(store.edit("sample",root.path(),layer.id,|l|l.add(wrong)).is_err());
        let mut invalid=item;if let Some(AnnotationSemantic::Box3d(b))=&mut invalid.semantic {b.min[2]=b.max[2];}
        assert!(store.edit("sample",root.path(),layer.id,|l|l.add(invalid)).is_err());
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
                    AnnotationSemantic::Graph(_) | AnnotationSemantic::Box3d(_) => None,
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
        fs::write(root.path().join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        let store = AnnotationStore::default();
        assert_eq!(store.revision("sample", root.path()).unwrap(), 0);

        store.cache_prepared_binding(b"recipe-0".to_vec(), LocalSession::default());
        assert!(store.cached_prepared_binding(b"recipe-0").is_some());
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
        assert!(store.cached_prepared_binding(b"recipe-0").is_none());

        store.cache_prepared_binding(b"recipe-1".to_vec(), LocalSession::default());
        store
            .edit("sample", root.path(), layer.id, |layer| {
                layer.visible = false;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.revision("sample", root.path()).unwrap(), 2);
        assert!(store.cached_prepared_binding(b"recipe-1").is_none());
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
