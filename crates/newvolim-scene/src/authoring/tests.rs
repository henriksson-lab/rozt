// rust-refactor: test-only
use super::*;
use newvolim_protocol::{AnnotationSemantic, OrthogonalPlane};

#[test]
fn planar_annotations_have_axis_correct_cross_sections() {
    let annotation = Annotation {
        geometry: Geometry::rect(2.0, 3.0, 8.0, 11.0),
        orthogonal_plane: OrthogonalPlane::Xy,
        plane: Plane::at(2, 0),
        z_extent: 3,
        ..Annotation::default()
    };
    assert_eq!(
        annotation.geometry_in_orthogonal_plane(OrthogonalPlane::Xz, 5.0, 0, 0.5),
        Some(Geometry::Polygon(vec![vec![
            [2.0, 2.0],
            [8.0, 2.0],
            [8.0, 5.0],
            [2.0, 5.0],
            [2.0, 2.0],
        ]]))
    );
    assert_eq!(
        annotation.geometry_in_orthogonal_plane(OrthogonalPlane::Yz, 4.0, 0, 0.5),
        Some(Geometry::Polygon(vec![vec![
            [3.0, 2.0],
            [11.0, 2.0],
            [11.0, 5.0],
            [3.0, 5.0],
            [3.0, 2.0],
        ]]))
    );
}

#[test]
fn class_colours_are_stable_by_name() {
    assert_eq!(class_color("vessel"), class_color("vessel"));
    assert_ne!(class_color("vessel"), class_color("cell"));
}

#[test]
fn graph_clipping_does_not_project_a_remote_branch_into_a_slice() {
    let graph: newvolim_protocol::TraceGraphData = serde_json::from_value(serde_json::json!({
            "graphId":"trace",
            "coordinateSystem":{"id":"source","datasetId":"d","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":[{"id":"a","position":[0.,0.,0.]},{"id":"b","position":[10.,0.,10.]},{"id":"c","position":[2.,9.,5.]}],
            "edges":[{"id":"ab","source":"a","target":"b"}]
        })).unwrap();
    let annotation = Annotation {
        semantic: Some(AnnotationSemantic::Graph(graph)),
        ..Annotation::default()
    };
    let Some(Geometry::MultiLineString(lines)) =
        annotation.geometry_in_orthogonal_plane(OrthogonalPlane::Xy, 5.0, 0, 0.5)
    else {
        panic!("graph should intersect the XY slab");
    };
    assert_eq!(lines[0], vec![[4.5, 0.], [5.5, 0.]]);
    assert_eq!(lines[1], vec![[2., 9.], [2., 9.]]);
    assert!(annotation
        .geometry_in_orthogonal_plane(OrthogonalPlane::Xy, 20.0, 0, 0.5)
        .is_none());
    let Some(Geometry::MultiLineString(lines)) =
        annotation.geometry_in_orthogonal_plane(OrthogonalPlane::Yz, 5.0, 0, 0.5)
    else {
        panic!("graph should intersect the YZ slab");
    };
    assert_eq!(lines[0], vec![[0., 4.5], [0., 5.5]]);
}

fn square(x0: f64, y0: f64, size: f64) -> Vec<Point> {
    vec![
        [x0, y0],
        [x0 + size, y0],
        [x0 + size, y0 + size],
        [x0, y0 + size],
    ]
}

#[test]
fn a_geometry_serialises_as_geojson() {
    let geometry = Geometry::Polygon(vec![square(0.0, 0.0, 10.0)]);
    let json = serde_json::to_value(&geometry).unwrap();
    assert_eq!(json["type"], "Polygon");
    assert_eq!(json["coordinates"][0][1], serde_json::json!([10.0, 0.0]));
    // And back, which is what makes the wire form and the file form one form.
    let back: Geometry = serde_json::from_value(json).unwrap();
    assert_eq!(back, geometry);
}

#[test]
fn a_hole_excludes_the_middle() {
    let with_hole = Geometry::Polygon(vec![square(0.0, 0.0, 100.0), square(40.0, 40.0, 20.0)]);
    assert!(with_hole.contains(10.0, 10.0, 0.0), "inside the ring");
    assert!(!with_hole.contains(50.0, 50.0, 0.0), "inside the hole");
    assert!(!with_hole.contains(150.0, 50.0, 0.0), "outside entirely");
    // The hole's own edge is still grabbable, or it could not be edited.
    assert!(with_hole.contains(50.0, 40.0, 2.0));
    // Area is the ring minus the hole: 10000 - 400.
    assert_eq!(with_hole.area(), 9600.0);
}

#[test]
fn a_line_is_hit_along_its_length_not_just_at_its_vertices() {
    let line = Geometry::LineString(vec![[0.0, 0.0], [100.0, 0.0]]);
    assert!(line.contains(50.0, 0.0, 1.0), "on the segment");
    assert!(line.contains(50.0, 3.0, 4.0), "within the pad");
    assert!(!line.contains(50.0, 20.0, 4.0), "beyond it");
    assert_eq!(line.area(), 0.0);
}

#[test]
fn a_point_wins_over_a_region_that_surrounds_it() {
    let region = Annotation {
        geometry: Geometry::Polygon(vec![square(0.0, 0.0, 100.0)]),
        ..Default::default()
    };
    let cell = Annotation {
        id: 1,
        geometry: Geometry::Point([50.0, 50.0]),
        ..Default::default()
    };
    let set = [region, cell.clone()];
    assert_eq!(pick_annotation(&set, 51.0, 50.0, 4.0), Some(&cell));
}

#[test]
fn the_smallest_containing_shape_is_the_one_meant() {
    let outer = Annotation {
        geometry: Geometry::Polygon(vec![square(0.0, 0.0, 100.0)]),
        ..Default::default()
    };
    let inner = Annotation {
        id: 1,
        geometry: Geometry::Polygon(vec![square(40.0, 40.0, 20.0)]),
        ..Default::default()
    };
    let set = [outer.clone(), inner.clone()];
    assert_eq!(
        pick_annotation(&set, 50.0, 50.0, 0.0).map(|a| a.id),
        Some(1)
    );
    assert_eq!(pick_annotation(&set, 5.0, 5.0, 0.0).map(|a| a.id), Some(0));
    assert!(pick_annotation(&set, 500.0, 5.0, 0.0).is_none());
}

#[test]
fn a_z_extent_spans_a_range_of_planes_and_nothing_else() {
    let mut item = Annotation::rect(0.0, 0.0, 10.0, 10.0, Plane::at(4, 0));
    assert!(item.at_plane(4, 0));
    assert!(!item.at_plane(5, 0), "one plane by default");
    item.z_extent = 3;
    assert!(item.at_plane(4, 0) && item.at_plane(7, 0));
    assert!(!item.at_plane(8, 0) && !item.at_plane(3, 0));
    assert!(
        !item.at_plane(5, 1),
        "a different frame is a different picture"
    );
}

#[test]
fn dragging_moves_every_coordinate_and_a_corner_scales_about_the_other() {
    let mut geometry = Geometry::Polygon(vec![square(10.0, 10.0, 10.0)]);
    geometry.translate(5.0, -5.0);
    assert_eq!(geometry.bounds(), Some([15.0, 5.0, 25.0, 15.0]));
    // Grow by two about the top-left corner.
    geometry.scale_about(15.0, 5.0, 2.0, 2.0);
    assert_eq!(geometry.bounds(), Some([15.0, 5.0, 35.0, 25.0]));
}

#[test]
fn moving_a_vertex_keeps_a_ring_closed() {
    let mut ring = Geometry::Polygon(vec![square(0.0, 0.0, 10.0)]);
    // `square` is open; close it, as a file would.
    if let Geometry::Polygon(rings) = &mut ring {
        let first = rings[0][0];
        rings[0].push(first);
    }
    assert!(ring.move_vertex(0, 0, 5.0, 5.0));
    let last = {
        let Geometry::Polygon(rings) = &ring else {
            panic!()
        };
        assert_eq!(rings[0][0], [5.0, 5.0]);
        assert_eq!(
            rings[0].last(),
            rings[0].first(),
            "the seam must not spring open"
        );
        rings[0].len() - 1
    };
    // Moving the closing vertex moves the first one too.
    assert!(ring.move_vertex(0, last, -5.0, -5.0));
    let Geometry::Polygon(rings) = &ring else {
        panic!()
    };
    assert_eq!(rings[0][0], [0.0, 0.0]);
    assert_eq!(rings[0].last(), rings[0].first());
}

#[test]
fn a_vertex_can_be_inserted_and_removed_but_not_below_a_shape() {
    let mut triangle =
        Geometry::Polygon(vec![vec![[0.0, 0.0], [10.0, 0.0], [5.0, 10.0], [0.0, 0.0]]]);
    assert!(triangle.insert_vertex(0, 0, [5.0, -2.0]));
    let Geometry::Polygon(rings) = &triangle else {
        panic!()
    };
    assert_eq!(rings[0][1], [5.0, -2.0]);
    assert_eq!(rings[0].len(), 5);

    assert!(triangle.remove_vertex(0, 1), "back to a triangle");
    // A triangle is the floor: taking another corner stops it being a ring.
    assert!(!triangle.remove_vertex(0, 1));

    let mut line = Geometry::LineString(vec![[0.0, 0.0], [1.0, 1.0], [2.0, 0.0]]);
    assert!(line.remove_vertex(0, 1));
    assert!(
        !line.remove_vertex(0, 0),
        "two ends is the floor for a line"
    );

    // A point set has no path to edit.
    let mut dot = Geometry::Point([1.0, 1.0]);
    assert!(!dot.move_vertex(0, 0, 1.0, 1.0));
    assert!(!dot.remove_vertex(0, 0));
}

#[test]
fn vertices_are_addressed_the_same_way_handles_are_drawn() {
    // `paths_mut` and `outlines` must walk rings in the same order, or a
    // handle index means one shape to the canvas and another to the edit.
    let geometry = Geometry::MultiPolygon(vec![
        vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 3.0)],
        vec![square(50.0, 50.0, 10.0)],
    ]);
    let outlines = geometry.outlines();
    let mut geometry = geometry;
    let paths = geometry.paths_mut();
    assert_eq!(paths.len(), outlines.len());
    for (path, outline) in paths.iter().zip(&outlines) {
        assert_eq!(path[0], outline[0], "same ring, same order");
    }
}

#[test]
fn a_new_shape_nests_under_the_smallest_thing_that_covers_it() {
    let region = Annotation {
        id: 1,
        geometry: Geometry::Polygon(vec![square(0.0, 0.0, 100.0)]),
        ..Default::default()
    };
    let inner = Annotation {
        id: 2,
        geometry: Geometry::Polygon(vec![square(10.0, 10.0, 50.0)]),
        parent: Some(1),
        ..Default::default()
    };
    let set = [region, inner];

    let cell = Annotation {
        id: 3,
        geometry: Geometry::Point([20.0, 20.0]),
        ..Default::default()
    };
    assert_eq!(
        containing_parent(&set, &cell),
        Some(2),
        "the smallest that covers it"
    );

    // Outside the inner one, still inside the region.
    let elsewhere = Annotation {
        id: 4,
        geometry: Geometry::Point([90.0, 90.0]),
        ..Default::default()
    };
    assert_eq!(containing_parent(&set, &elsewhere), Some(1));

    // Outside everything.
    let away = Annotation {
        id: 5,
        geometry: Geometry::Point([500.0, 500.0]),
        ..Default::default()
    };
    assert_eq!(containing_parent(&set, &away), None);

    // Poking out of a region is not being inside it.
    let straddles = Annotation {
        id: 6,
        geometry: Geometry::LineString(vec![[20.0, 20.0], [200.0, 20.0]]),
        ..Default::default()
    };
    assert_eq!(containing_parent(&set, &straddles), None);

    // A region on another slice does not enclose anything here.
    let deeper = Annotation {
        id: 7,
        geometry: Geometry::Point([20.0, 20.0]),
        plane: Plane::at(40, 0),
        ..Default::default()
    };
    assert_eq!(containing_parent(&set, &deeper), None);
}

#[test]
fn tree_order_puts_each_parent_before_its_own_children() {
    let make = |id: u64, parent: Option<u64>| Annotation {
        id,
        parent,
        geometry: Geometry::Point([id as f64, 0.0]),
        ..Default::default()
    };
    // Deliberately out of order, and with a dangling parent.
    let set = [
        make(3, Some(1)),
        make(1, None),
        make(4, Some(3)),
        make(2, Some(1)),
        make(9, Some(99)),
    ];
    let order: Vec<(u64, usize)> = in_tree_order(&set)
        .into_iter()
        .map(|(a, depth)| (a.id, depth))
        .collect();
    assert_eq!(order, vec![(1, 0), (3, 1), (4, 2), (2, 1), (9, 0)]);
}

#[test]
fn a_cycle_does_not_hang_or_lose_a_row() {
    // A hand-edited file can claim this; the list still has to render.
    let make = |id: u64, parent: u64| Annotation {
        id,
        parent: Some(parent),
        geometry: Geometry::Point([0.0, 0.0]),
        ..Default::default()
    };
    let set = [make(1, 2), make(2, 1)];
    let order = in_tree_order(&set);
    assert_eq!(order.len(), 2, "both rows are listed");
}

#[test]
fn a_name_identifies_one_object_and_a_class_says_what_kind_it_is() {
    let mut item = Annotation::rect(0.0, 0.0, 10.0, 10.0, Plane::default());
    item.label = "Tumor".into();
    assert_eq!(
        item.display_name(),
        "Tumor",
        "a class, when there is no name"
    );
    item.name = Some("Region 3".into());
    assert_eq!(item.display_name(), "Region 3", "the name wins");
    item.name = Some(String::new());
    assert_eq!(item.display_name(), "Tumor", "an empty name is no name");
}

#[test]
fn a_scale_of_one_moves_nothing_at_all() {
    // Not merely "moves nothing visible": `ox + (p - ox)` is not always `p`,
    // and a resize drag that ends where it began must be a no-op so that
    // undoing it restores the original bit for bit.
    let original = Geometry::Polygon(vec![vec![
        [318.9508056640625, 109.11475372314453],
        [261.6368103027344, 123.95240020751953],
        [309.1172790527344, 123.95240020751953],
        [318.9508056640625, 109.11475372314453],
    ]]);
    let mut scaled = original.clone();
    scaled.scale_about(100.0, 100.0, 1.0, 1.0);
    assert_eq!(scaled, original);
}

#[test]
fn a_rectangle_is_a_closed_ring_of_four_corners() {
    let Geometry::Polygon(rings) = Geometry::rect(30.0, 40.0, 10.0, 20.0) else {
        panic!("not a polygon");
    };
    // Backwards corners come out the right way round.
    assert_eq!(rings[0][0], [10.0, 20.0]);
    assert_eq!(rings[0].len(), 5, "closed");
    assert_eq!(rings[0].first(), rings[0].last());
}
