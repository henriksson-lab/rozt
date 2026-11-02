//! Pure annotation geometry construction and SVG projection.

use crate::ui_capabilities::ToolCapability as AnnotationTool;
use newvolim_scene::authoring::Geometry;

pub(in crate::app) fn annotation_geometry(
    tool: AnnotationTool,
    points: &[[f64; 2]],
) -> Option<(Geometry, bool)> {
    let first = *points.first()?;
    let last = *points.last()?;
    match tool {
        AnnotationTool::Point => Some((Geometry::Point(first), false)),
        AnnotationTool::Rectangle => {
            Some((Geometry::rect(first[0], first[1], last[0], last[1]), false))
        }
        AnnotationTool::Ellipse => {
            let (cx, cy) = ((first[0] + last[0]) * 0.5, (first[1] + last[1]) * 0.5);
            let (rx, ry) = (
                (first[0] - last[0]).abs() * 0.5,
                (first[1] - last[1]).abs() * 0.5,
            );
            if rx < 0.01 || ry < 0.01 {
                return None;
            }
            let mut ring = (0..48)
                .map(|step| {
                    let a = std::f64::consts::TAU * step as f64 / 48.0;
                    [cx + rx * a.cos(), cy + ry * a.sin()]
                })
                .collect::<Vec<_>>();
            ring.push(ring[0]);
            Some((Geometry::Polygon(vec![ring]), true))
        }
        AnnotationTool::Polygon | AnnotationTool::FreehandRegion => {
            let mut ring = simplify_annotation_points(points);
            if ring.len() < 3 {
                return None;
            }
            if ring.first() != ring.last() {
                ring.push(ring[0]);
            }
            Some((Geometry::Polygon(vec![ring]), false))
        }
        AnnotationTool::Polyline | AnnotationTool::FreehandLine => {
            let path = simplify_annotation_points(points);
            (path.len() >= 2).then_some((Geometry::LineString(path), false))
        }
        AnnotationTool::Pan
        | AnnotationTool::Select
        | AnnotationTool::Profile
        | AnnotationTool::SamArea
        | AnnotationTool::SamPositive
        | AnnotationTool::SamNegative
        | AnnotationTool::SamBox
        | AnnotationTool::SamPolygon
        | AnnotationTool::SamBrushAdd
        | AnnotationTool::SamBrushSubtract
        | AnnotationTool::SamBrushErase
        | AnnotationTool::SamCorrectionAdd
        | AnnotationTool::SamCorrectionRemove
        | AnnotationTool::SamCorrectionPick
        | AnnotationTool::LandmarkPlace
        | AnnotationTool::LandmarkSelect
        | AnnotationTool::LandmarkRelocate => None,
    }
}

fn simplify_annotation_points(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for point in points {
        if out
            .last()
            .is_none_or(|last: &[f64; 2]| (point[0] - last[0]).hypot(point[1] - last[1]) >= 0.5)
        {
            out.push(*point);
        }
    }
    out
}

pub(in crate::app) fn annotation_svg_path(geometry: &Geometry, point_radius: f64) -> String {
    let mut result = String::new();
    for point in geometry.markers() {
        let (x, y, r) = (point[0], point[1], point_radius);
        result.push_str(&format!(
            "M {} {} a {r} {r} 0 1 0 {} 0 a {r} {r} 0 1 0 {} 0 ",
            x - r,
            y,
            2.0 * r,
            -2.0 * r
        ));
    }
    for path in geometry.outlines() {
        for (index, point) in path.iter().enumerate() {
            result.push_str(&format!(
                "{} {} {} ",
                if index == 0 { "M" } else { "L" },
                point[0],
                point[1]
            ));
        }
    }
    result
}
