//! QuPath GeoJSON interchange adapter.

mod read;
mod schema;
mod write;

#[cfg(test)]
pub(crate) use read::parse;
pub(crate) use read::parse_document;
pub(crate) use write::{write, write_document};

#[cfg(test)]
mod tests {
    use newvolim_protocol::{
        AnnotationSemantic, Axis3, LandmarkCoordinateSpace, LandmarkCoordinateSystem, LandmarkData,
        LandmarkPosition, OrthogonalPlane, PropertyValue,
    };
    use newvolim_scene::authoring::{Annotation, Geometry, Plane};

    #[test]
    fn invalid_explicit_graph_semantics_are_rejected_instead_of_downgraded_to_2d() {
        let mut feature = serde_json::json!({"type":"Feature",
            "geometry":{"type":"LineString","coordinates":[[0.,0.],[1.,1.]]},
            "properties":{"roztSemantic":{"kind":"graph","data":{
                "graphId":"g", "coordinateSystem":{"id":"frame","datasetId":"d","sourceRevision":"r",
                    "axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
                "nodes":[{"id":"a","position":[0.,0.,2.]},{"id":"b","position":[1.,1.,3.]}],
                "edges":[{"id":"ab","source":"a","target":"b"}],
                "attributes":{"clipHalfwidthMm":0.4}
            }}}});
        let error = super::parse(&serde_json::to_vec(&feature).unwrap()).unwrap_err();
        assert!(format!("{error:#}").contains("invalid roztSemantic"));
        feature["properties"]["roztSemantic"]["data"]["attributes"]["clipHalfwidthMm"] = serde_json::json!("0.4");
        let valid = super::parse(&serde_json::to_vec(&feature).unwrap()).unwrap();
        assert!(matches!(valid[0].semantic, Some(AnnotationSemantic::Graph(_))));
        feature["properties"].as_object_mut().unwrap().remove("roztSemantic");
        assert!(super::parse(&serde_json::to_vec(&feature).unwrap()).unwrap()[0].semantic.is_none());
    }

    #[test]
    fn qupath_geojson_round_trips_holes_classes_and_plane() {
        let mut annotation = Annotation {
            id: 7,
            geometry: Geometry::Polygon(vec![
                vec![
                    [0.0, 0.0],
                    [10.0, 0.0],
                    [10.0, 10.0],
                    [0.0, 10.0],
                    [0.0, 0.0],
                ],
                vec![[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [2.0, 2.0]],
            ]),
            plane: Plane::at(3, 0),
            label: "cell: mitotic".into(),
            ..Annotation::default()
        };
        annotation.uuid = Some("1234".into());
        annotation.measurements.insert("area".into(), 96.0);
        let written = super::write(&[annotation.clone()]).unwrap();
        let read = super::parse(&written).unwrap();
        assert_eq!(read.len(), 1);
        let mut expected = annotation;
        expected.id = 0;
        assert_eq!(read[0], expected);
    }

    #[test]
    fn rozt_side_plane_extension_round_trips_and_legacy_defaults_to_xy() {
        let side = Annotation {
            geometry: Geometry::rect(2.0, 3.0, 8.0, 11.0),
            orthogonal_plane: OrthogonalPlane::Yz,
            plane: Plane::at(7, 0),
            ..Annotation::default()
        };
        let bytes = super::write(&[side]).unwrap();
        let encoded: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(encoded[super::schema::ROZT_SCHEMA], 2);
        let decoded = super::parse(&bytes).unwrap();
        assert_eq!(decoded[0].orthogonal_plane, OrthogonalPlane::Yz);
        assert_eq!(decoded[0].plane.z, 7);

        let legacy = br#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{"objectType":"annotation"}}"#;
        assert_eq!(
            super::parse(legacy).unwrap()[0].orthogonal_plane,
            OrthogonalPlane::Xy
        );
    }

    #[test]
    fn typed_landmark_round_trips_without_using_the_compatibility_plane_as_authority() {
        let semantic = AnnotationSemantic::Landmark(LandmarkData {
            landmark_id: "landmark-19".into(),
            coordinate_system: LandmarkCoordinateSystem {
                id: "dataset:sample:level-zero-voxel-centres".into(),
                dataset_id: "sample".into(),
                source_revision: "rev-7".into(),
                axes: vec![Axis3::X, Axis3::Y, Axis3::Z],
                units: vec![Some("micrometer".into()); 3],
                space: LandmarkCoordinateSpace::LevelZeroVoxelCenter,
            },
            position: LandmarkPosition::D3 {
                coordinates: [12.25, 8.5, 4.75],
            },
            landmark_type: Some("bifurcation".into()),
            description: None,
            confidence: Some(0.9),
            enabled: true,
        });
        let item = Annotation {
            geometry: Geometry::Point([12.25, 8.5]),
            plane: Plane::at(5, 0),
            semantic: Some(semantic),
            ..Annotation::default()
        };
        let bytes = super::write(&[item.clone()]).unwrap();
        let decoded = super::parse(&bytes).unwrap();
        assert_eq!(decoded[0].semantic, item.semantic);
        assert_eq!(
            decoded[0].geometry_in_orthogonal_plane(OrthogonalPlane::Xz, 8.5, 0, 0.01),
            Some(Geometry::Point([12.25, 4.75]))
        );
        assert_eq!(
            decoded[0].geometry_in_orthogonal_plane(OrthogonalPlane::Xz, 9.0, 0, 0.01),
            None
        );
    }

    #[test]
    fn unknown_qupath_members_and_native_typed_properties_round_trip_losslessly() {
        let source: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/property_compat/qupath-foreign.geojson"
        )))
        .unwrap();
        let document = super::parse_document(&serde_json::to_vec(&source).unwrap()).unwrap();
        assert_eq!(document.annotations[0].measurements["Area µm²"], 12.25);
        assert_eq!(document.annotations[0].metadata["Reviewer Name"], "Ada");
        let phenotype = newvolim_protocol::PropertyKey::new("user:phenotype").unwrap();
        assert_eq!(
            document.annotations[0]
                .properties
                .get(&phenotype)
                .unwrap()
                .value,
            PropertyValue::Category("mitotic".into())
        );

        let output =
            super::write_document(&document.annotations, &document.foreign_collection).unwrap();
        let round_trip: serde_json::Value = serde_json::from_slice(&output).unwrap();
        for pointer in [
            "/qupathVersion",
            "/vendorRoot",
            "/features/0/vendorFeature",
            "/features/0/geometry/vendorGeometry",
            "/features/0/nucleusGeometry/vendorNucleus",
            "/features/0/properties/vendorProperty",
            "/features/0/properties/classification/vendorClass",
            "/features/0/properties/measurements",
            "/features/0/properties/metadata",
            "/features/0/properties/roztProperties",
        ] {
            assert_eq!(
                round_trip.pointer(pointer),
                source.pointer(pointer),
                "{pointer}"
            );
        }

        let reparsed = super::parse_document(&output).unwrap();
        assert_eq!(reparsed.foreign_collection, document.foreign_collection);
        assert_eq!(reparsed.annotations, document.annotations);
    }
}
