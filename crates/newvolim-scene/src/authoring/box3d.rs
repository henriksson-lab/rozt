//! Spatial box projection. Accepts transformed corners, so an oblique image stays a box,
//! rather than becoming its world AABB. No camera or handedness convention lives here.
use super::Geometry;
use newvolim_protocol::OrthogonalPlane;
pub const EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

pub fn slice_geometry(
    corners: [[f64; 3]; 8],
    plane: OrthogonalPlane,
    cut: f64,
) -> Option<Geometry> {
    if !cut.is_finite() || corners.iter().flatten().any(|x| !x.is_finite()) {
        return None;
    }
    let (h, v, d) = plane.frame().axis_indices();
    let tolerance = corners
        .iter()
        .map(|p| (p[d] - cut).abs())
        .fold(1., f64::max)
        * 1e-10;
    let mut points: Vec<[f64; 2]> = Vec::with_capacity(6);
    let mut add = |p: [f64; 3]| {
        let p = [p[h], p[v]];
        if !points
            .iter()
            .any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) < tolerance)
        {
            points.push(p);
        }
    };
    for (a, b) in EDGES {
        let (a, b) = (corners[a], corners[b]);
        let (da, db) = (a[d] - cut, b[d] - cut);
        if da.abs() <= tolerance {
            add(a);
        }
        if db.abs() <= tolerance {
            add(b);
        }
        if (da < -tolerance && db > tolerance) || (db < -tolerance && da > tolerance) {
            let t = da / (da - db);
            add(std::array::from_fn(|i| a[i] + t * (b[i] - a[i])));
        }
    }
    match points.len() {
        0 => None,
        1 => Some(Geometry::Point(points[0])),
        2 => Some(Geometry::LineString(points)),
        _ => {
            let center = [
                points.iter().map(|p| p[0]).sum::<f64>() / points.len() as f64,
                points.iter().map(|p| p[1]).sum::<f64>() / points.len() as f64,
            ];
            points.sort_by(|a, b| {
                (a[1] - center[1])
                    .atan2(a[0] - center[0])
                    .total_cmp(&(b[1] - center[1]).atan2(b[0] - center[0]))
            });
            points.push(points[0]);
            Some(Geometry::Polygon(vec![points]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::Box3dData;
    fn bounds() -> Box3dData {
        Box3dData {
            dataset_id: "d".into(),
            source_revision: "r".into(),
            min: [1., 2., 3.],
            max: [5., 8., 11.],
        }
    }
    #[test]
    fn slices_and_absence() {
        let b = bounds();
        for plane in [
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ] {
            let (h, v, d) = plane.frame().axis_indices();
            let g = slice_geometry(b.corners(), plane, (b.min[d] + b.max[d]) / 2.).unwrap();
            assert_eq!(g.bounds(), Some([b.min[h], b.min[v], b.max[h], b.max[v]]));
            assert!(slice_geometry(b.corners(), plane, b.max[d] + 1.).is_none());
        }
    }
    #[test]
    fn oblique_slice_uses_edges_not_aabb() {
        let c = Box3dData {
            min: [-1.; 3],
            max: [1.; 3],
            ..bounds()
        }
        .corners()
        .map(|[x, y, z]| [x + y, y - x, z]);
        let g = slice_geometry(c, OrthogonalPlane::Xy, 0.).unwrap();
        assert!(g.contains(0., 0., 0.));
        assert!(!g.contains(1.9, 1.9, 0.));
        assert_eq!(g.outlines()[0].len(), 5);
    }
    #[test]
    fn tiny_boxes_do_not_expand_untouched_faces() {
        let b=Box3dData{min:[0.;3],max:[1e-7;3],..bounds()};
        assert_eq!(b.move_corner(0,[0.;3]),Some(b.clone()));
        let next=b.move_corner(0,[0.,-1e-7,0.]).unwrap();
        assert_eq!(next.min[0],0.);assert_eq!(next.min[2],0.);assert!(next.validate().is_ok());
    }
    #[test]
    fn persistence_and_crossing_are_valid() {
        let b = bounds();
        let text = serde_json::to_string(&newvolim_protocol::AnnotationSemantic::Box3d(b.clone()))
            .unwrap();
        let decoded: newvolim_protocol::AnnotationSemantic = serde_json::from_str(&text).unwrap();
        assert_eq!(
            decoded,
            newvolim_protocol::AnnotationSemantic::Box3d(b.clone())
        );
        let next = b.move_corner(0, [100.; 3]).unwrap();
        assert!(next.validate().is_ok());
        assert_eq!(next.max, b.max);
        assert!(b.move_corner(8, [1.; 3]).is_none());
        assert!(b.move_corner(0, [f64::NAN; 3]).is_none());
    }
}
