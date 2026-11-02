// rust-refactor: test-only
use super::*;

#[test]
fn bulk_annotation_replacement_is_atomic_and_rejects_duplicate_ids() {
    let annotation = |id| {
        Annotation::new(
            AnnotationId(id),
            format!("annotation-{id}"),
            AnnotationGeometry::Point([id as f64, 0.0, 0.0]),
            [255, 0, 0],
        )
        .unwrap()
    };
    let mut scene = Scene::default();
    scene
        .replace_annotations(vec![annotation(1), annotation(2)])
        .unwrap();
    assert_eq!(scene.annotations().len(), 2);
    assert!(scene
        .replace_annotations(vec![annotation(3), annotation(3)])
        .is_err());
    assert_eq!(
        scene
            .annotations()
            .iter()
            .map(|item| item.id.0)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[test]
fn source_annotation_geometry_follows_instance_without_editing_original() {
    let source = LayerTransform::new([0.5, 1., 2.], [3., 4., 5.]).unwrap();
    let q = std::f64::consts::FRAC_1_SQRT_2;
    let target = source
        .with_placement(RigidPlacement::new([0., 0., q, q], [10., 20., 30.]).unwrap())
        .unwrap();
    let geometry = AnnotationGeometry::Rectangle {
        center: source.voxel_to_world([2., 3., 4.]),
        half_axes: [[1., 0., 0.], [0., 2., 0.]],
    };
    let before = geometry.clone();
    let moved = geometry.mapped_between_images(source, target);
    let AnnotationGeometry::Rectangle { center, half_axes } = moved else {
        panic!("geometry kind changed")
    };
    for (a, b) in center.into_iter().zip([3., 24., 43.]) {
        assert!((a - b).abs() < 1e-12);
    }
    assert!(half_axes[0][0].abs() < 1e-12 && (half_axes[0][1] - 1.).abs() < 1e-12);
    assert!((half_axes[1][0] + 2.).abs() < 1e-12 && half_axes[1][1].abs() < 1e-12);
    assert_eq!(geometry, before);
}

#[test]
fn anisotropic_transform_preserves_each_axis() {
    let transform = LayerTransform::new([0.5, 0.5, 5.0], [10.0, 20.0, 30.0]).unwrap();

    assert_eq!(
        transform.voxel_to_world([4.0, 6.0, 2.0]),
        [12.0, 23.0, 40.0]
    );
    assert_eq!(
        transform.world_to_voxel([12.0, 23.0, 40.0]),
        [4.0, 6.0, 2.0]
    );
    assert_eq!(
        transform.world_direction_to_voxel([1.0, 2.0, 10.0]),
        [2.0, 4.0, 2.0]
    );
}

#[test]
fn rigid_instance_placement_preserves_authored_anisotropic_calibration() {
    let q = std::f64::consts::FRAC_1_SQRT_2;
    let source = LayerTransform::new([2., 3., 5.], [10., 20., 30.]).unwrap();
    let placed = source
        .with_placement(RigidPlacement::new([0., 0., q, q], [100., -10., 7.]).unwrap())
        .unwrap();
    assert_eq!(placed.scale, source.scale);
    assert_eq!(placed.translation, source.translation);
    let v = [1., 2., 3.];
    let world = placed.voxel_to_world(v);
    for (a, b) in world.into_iter().zip([74., 2., 52.]) {
        assert!((a - b).abs() < 1e-12);
    }
    for (a, b) in placed.world_to_voxel(world).into_iter().zip(v) {
        assert!((a - b).abs() < 1e-12);
    }
    let direction = [1., -2., 3.];
    let physical = placed.voxel_direction_to_world(direction);
    for (a, b) in placed
        .world_direction_to_voxel(physical)
        .into_iter()
        .zip(direction)
    {
        assert!((a - b).abs() < 1e-12);
    }
    let n = placed.voxel_normal_to_world([1., 1., 0.]).unwrap();
    let tangent = placed.voxel_direction_to_world([1., -1., 0.]);
    assert!(n.iter().zip(tangent).map(|(a, b)| a * b).sum::<f64>().abs() < 1e-12);
    assert_eq!(source.placement, RigidPlacement::IDENTITY);
}

#[test]
fn rotated_bounds_cover_all_corners_and_legacy_json_stays_compatible() {
    let a = std::f64::consts::FRAC_PI_8;
    let p = RigidPlacement::new([0., 0., a.sin(), a.cos()], [0.; 3]).unwrap();
    let t = LayerTransform::new([1., 2., 3.], [0.; 3])
        .unwrap()
        .with_placement(p)
        .unwrap();
    let [lo, hi] = t.voxel_bounds_to_world([-0.5; 3], [3.5, 4.5, 5.5]);
    assert!(lo[0] < -6. && hi[0] > 3.); // min/max are not one diagonal pair
    for bits in 0..8 {
        let v = std::array::from_fn(|d| {
            if bits & (1 << d) == 0 {
                -0.5
            } else {
                [3.5, 4.5, 5.5][d]
            }
        });
        let q = t.voxel_to_world(v);
        for d in 0..3 {
            assert!(q[d] >= lo[d] && q[d] <= hi[d]);
        }
    }
    let legacy = r#"{"scale":[1,2,3],"translation":[10,20,30]}"#;
    let source: LayerTransform = serde_json::from_str(legacy).unwrap();
    assert!(source.placement.is_identity());
    assert!(serde_json::to_value(source)
        .unwrap()
        .get("placement")
        .is_none());
    let encoded = serde_json::to_string(&t).unwrap();
    assert_eq!(serde_json::from_str::<LayerTransform>(&encoded).unwrap(), t);
}

#[test]
fn rejects_non_physical_scale_and_invalid_display_state() {
    assert!(LayerTransform::new([1.0, 0.0, 1.0], [0.0; 3]).is_err());
    assert!(ChannelWindow::new(4.0, 3.0).is_err());
    let window = ChannelWindow::new(0.0, 1.0).unwrap();
    assert!(ChannelState::new(true, [255; 3], window, 1.1).is_err());
}

#[test]
fn label_palettes_are_sparse_deterministic_and_attached_only_to_label_layers() {
    let background = LabelPaletteEntry::new(0, [0, 0, 0], 0.0).unwrap();
    let nucleus = LabelPaletteEntry::new(7, [255, 32, 16], 0.75).unwrap();
    let palette = LabelPalette::new(vec![background, nucleus]).unwrap();
    assert_eq!(palette.color_for(7), Some(nucleus));
    assert_eq!(palette.color_for(8), None);
    assert_eq!(palette.rgba_srgb_for(7), [255, 32, 16, 191]);
    assert_eq!(palette.rgba_srgb_for(8), [0, 0, 0, 0]);
    assert!(matches!(
        LabelPalette::new(vec![background, background]),
        Err(SceneError::DuplicateLabelValue(0))
    ));
    let layer = Layer::labels(
        LayerId(8),
        "segmentation",
        LayerTransform::IDENTITY,
        palette,
    );
    assert_eq!(layer.kind, LayerKind::Labels);
    assert!(layer.channels.is_empty());
    assert!(layer.label_palette.is_some());
    assert!(
        Layer::image(LayerId(9), "image", LayerTransform::IDENTITY, Vec::new())
            .label_palette
            .is_none()
    );
}

#[test]
fn layers_are_ordered_and_ids_are_unique() {
    let transform = LayerTransform::IDENTITY;
    let mut scene = Scene::default();
    scene
        .insert_layer(Layer::image(LayerId(7), "kidney", transform, Vec::new()))
        .unwrap();
    scene
        .insert_layer(Layer::image(LayerId(8), "vessels", transform, Vec::new()))
        .unwrap();

    assert_eq!(scene.layers()[0].name, "kidney");
    assert!(scene
        .insert_layer(Layer::image(LayerId(7), "duplicate", transform, Vec::new()))
        .is_err());
    scene.swap_layers(LayerId(7), LayerId(8)).unwrap();
    assert_eq!(
        scene
            .layers()
            .iter()
            .map(|layer| layer.id)
            .collect::<Vec<_>>(),
        [LayerId(8), LayerId(7)]
    );
    assert!(scene.swap_layers(LayerId(7), LayerId(99)).is_err());
    assert!(scene.remove_layer(LayerId(7)).is_some());
    assert_eq!(scene.layers().len(), 1);
}

#[test]
fn annotations_preserve_physical_coordinates_and_reject_degenerate_geometry() {
    let annotation = Annotation::new(
        AnnotationId(1),
        "vessel",
        AnnotationGeometry::Polyline(vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]),
        [0, 255, 128],
    )
    .unwrap();
    assert_eq!(annotation.id, AnnotationId(1));
    assert!(Annotation::new(
        AnnotationId(2),
        "bad",
        AnnotationGeometry::Polygon(vec![[0.0; 3]; 2]),
        [0; 3]
    )
    .is_err());
}

#[test]
fn mesh_validates_indices_degeneracy_finiteness_and_bounds() {
    let valid = AnnotationGeometry::TriangleMesh {
        vertices: vec![[10., 20., 30.], [12., 20., 30.], [10., 23., 31.]],
        triangles: vec![[0, 1, 2]],
        wireframe: false,
    };
    assert!(valid.validate().is_ok());
    let AnnotationGeometry::TriangleMesh { vertices, .. } = valid else {
        unreachable!()
    };
    for face in [[0, 1, 3], [0, 0, 2]] {
        assert!(AnnotationGeometry::TriangleMesh {
            vertices: vertices.clone(),
            triangles: vec![face],
            wireframe: false
        }
        .validate()
        .is_err());
    }
    assert!(AnnotationGeometry::TriangleMesh {
        vertices: vec![[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]],
        triangles: vec![[0, 1, 2]],
        wireframe: false
    }
    .validate()
    .is_err());
    assert!(AnnotationGeometry::TriangleMesh {
        vertices: vertices.clone(),
        triangles: vec![[0, 1, 2]; 1_025],
        wireframe: false
    }
    .validate()
    .is_err());
    let mut invalid = vertices;
    invalid[0][0] = f64::NAN;
    assert!(AnnotationGeometry::TriangleMesh {
        vertices: invalid,
        triangles: vec![[0, 1, 2]],
        wireframe: false
    }
    .validate()
    .is_err());
}
#[test]
fn planar_roi_shapes_keep_oblique_physical_axes_and_reject_degenerate_bases() {
    let ellipse = Annotation::new(
        AnnotationId(3),
        "oblique nucleus",
        AnnotationGeometry::Ellipse {
            center: [1.0, 2.0, 30.0],
            radii: [[4.0, 0.0, 1.0], [0.0, 3.0, 2.0]],
        },
        [1, 2, 3],
    )
    .unwrap();
    assert_eq!(ellipse.geometry.validate(), Ok(()));
    assert!(matches!(
        Annotation::new(
            AnnotationId(4),
            "line not an ellipse",
            AnnotationGeometry::Ellipse {
                center: [0.0; 3],
                radii: [[1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            },
            [0; 3],
        ),
        Err(SceneError::InvalidAnnotationBasis)
    ));
}

#[test]
fn scene_owns_annotations_independently_of_image_layers() {
    let mut scene = Scene::default();
    let point = Annotation::new(
        AnnotationId(9),
        "landmark",
        AnnotationGeometry::Point([1.0, 2.0, 3.0]),
        [255, 255, 0],
    )
    .unwrap();
    scene.insert_annotation(point).unwrap();
    assert_eq!(scene.annotations().len(), 1);
    assert!(scene
        .insert_annotation(scene.annotations()[0].clone())
        .is_err());
    assert!(scene.remove_annotation(AnnotationId(9)).is_some());
}

#[test]
fn persisted_annotations_are_validated_before_entering_a_scene() {
    let invalid_opacity = serde_json::json!({
        "id": 1,
        "label": "bad",
        "geometry": { "Point": [1.0, 2.0, 3.0] },
        "color_srgb": [1, 2, 3],
        "visible": true,
        "opacity": 1.5
    });
    assert!(serde_json::from_value::<Annotation>(invalid_opacity).is_err());

    let duplicate_scene = serde_json::json!({
        "layers": [],
        "annotations": [
            {
                "id": 4,
                "label": "a",
                "geometry": { "Point": [0.0, 0.0, 0.0] },
                "color_srgb": [1, 2, 3],
                "visible": true,
                "opacity": 1.0
            },
            {
                "id": 4,
                "label": "b",
                "geometry": { "Point": [1.0, 0.0, 0.0] },
                "color_srgb": [1, 2, 3],
                "visible": true,
                "opacity": 1.0
            }
        ]
    });
    assert!(serde_json::from_value::<Scene>(duplicate_scene).is_err());
}
