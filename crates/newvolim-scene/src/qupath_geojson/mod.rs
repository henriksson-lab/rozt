//! QuPath GeoJSON reader and writer ported from `omezarr_viewers-rs`.

mod read;
mod write;

pub use read::parse;
pub use write::write;

const Z_EXTENT: &str = "zExtent";
const T_EXTENT: &str = "tExtent";
const STROKE_WIDTH: &str = "strokeWidth";
const DENSE_REGION: &str = "denseRegion";
const ORTHOGONAL_PLANE: &str = "roztOrthogonalPlane";
const ROZT_SCHEMA: &str = "roztAnnotationSchema";

#[cfg(test)]
mod tests {
    use crate::qupath::{Annotation, Geometry, Plane};
    use newvolim_protocol::OrthogonalPlane;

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
        assert_eq!(encoded[super::ROZT_SCHEMA], 2);
        let decoded = super::parse(&bytes).unwrap();
        assert_eq!(decoded[0].orthogonal_plane, OrthogonalPlane::Yz);
        assert_eq!(decoded[0].plane.z, 7);

        let legacy = br#"{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{"objectType":"annotation"}}"#;
        assert_eq!(
            super::parse(legacy).unwrap()[0].orthogonal_plane,
            OrthogonalPlane::Xy
        );
    }
}
