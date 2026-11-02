// rust-refactor: test-only
use super::*;
fn graph() -> TraceGraphData {
    serde_json::from_value(serde_json::json!({
        "graphId":"trace", "coordinateSystem":{"id":"source","datasetId":"d","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
        "nodes":[{"id":"a","position":[0.,0.,0.]},{"id":"b","position":[10.,0.,10.]},{"id":"c","position":[2.,9.,5.]}],
        "edges":[{"id":"ab","source":"a","target":"b"}]
    })).unwrap()
}
#[test]
fn anisotropic_scene_mapping_and_geojson_roundtrip_keep_the_network() {
    let g = graph();
    let before = g.clone();
    let rendered = physical_geometry(&g, |p| {
        Ok([10. + p[0] * 2., 20. + p[1] * 3., 30. + p[2] * 7.])
    })
    .unwrap();
    assert_eq!(
        rendered[0],
        AnnotationGeometry::Polyline(vec![[10., 20., 30.], [30., 20., 100.]])
    );
    assert_eq!(rendered[1], AnnotationGeometry::Point([14., 47., 65.]));
    assert_eq!(g, before);
    let item = crate::qupath::Annotation {
        semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(g.clone())),
        locked: true,
        ..Default::default()
    };
    let bytes = crate::qupath_geojson::write(&[item]).unwrap();
    let decoded = crate::qupath_geojson::parse(&bytes).unwrap();
    assert_eq!(
        decoded[0].semantic,
        Some(newvolim_protocol::AnnotationSemantic::Graph(g))
    );
}
