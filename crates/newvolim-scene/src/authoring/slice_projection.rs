use super::{
    slice_geometry::{graph_slice_geometry, polygon_cross_sections, projected_line_cross_section},
    Annotation, AnnotationContent, Geometry,
};
use newvolim_protocol::{LandmarkPosition, OrthogonalPlane};

impl Annotation {
    /// Geometry to display in an orthogonal slice. The owning plane receives the original shape;
    /// another plane receives its geometric cross-section. Cross-sections are read-only because
    /// dragging their projected vertices would be ambiguous.
    pub fn geometry_in_orthogonal_plane(
        &self,
        target: OrthogonalPlane,
        cut: f64,
        t: i32,
        slab: f64,
    ) -> Option<Geometry> {
        match self.content() {
            AnnotationContent::Graph(graph) => {
                if t != self.plane.t {
                    return None;
                }
                return graph_slice_geometry(graph, target, cut, slab);
            }
            AnnotationContent::Landmark(landmark) => {
                if !landmark.enabled || t != self.plane.t {
                    return None;
                }
                return match landmark.position {
                    LandmarkPosition::D2 { coordinates } => {
                        (target == OrthogonalPlane::Xy).then_some(Geometry::Point(coordinates))
                    }
                    LandmarkPosition::D3 { coordinates } => {
                        let (uv, landmark_cut) = target.frame().xyz_to_plane(coordinates);
                        ((landmark_cut - cut).abs() <= slab.max(0.0)).then_some(Geometry::Point(uv))
                    }
                };
            }
            AnnotationContent::Geometry(_) => {}
        }
        if t < self.plane.t || t > self.plane.t + self.t_extent as i32 {
            return None;
        }
        if target == self.orthogonal_plane {
            return self
                .at_plane(cut.round() as i32, t)
                .then(|| self.geometry.clone());
        }

        let source = self.orthogonal_plane.frame();
        let target_frame = target.frame();
        let (source_h, source_v, _source_cut) = source.axis_indices();
        let target_cut_axis = target_frame.axis_indices().2;
        let sliced_axis = if target_cut_axis == source_h {
            0
        } else if target_cut_axis == source_v {
            1
        } else {
            return None;
        };
        let common_axis = 1 - sliced_axis;
        let depth = [
            self.plane.z as f64,
            self.plane.z as f64 + self.z_extent as f64,
        ];
        let project = |common: f64, source_depth: f64| {
            let mut uv = [0.0; 2];
            uv[sliced_axis] = cut;
            uv[common_axis] = common;
            target_frame
                .xyz_to_plane(source.plane_to_xyz(uv, source_depth))
                .0
        };
        let intervals_to_geometry = |intervals: Vec<[f64; 2]>| {
            let mut polygons = Vec::new();
            let mut lines = Vec::new();
            for [a, b] in intervals {
                let corners = [
                    project(a, depth[0]),
                    project(b, depth[0]),
                    project(b, depth[1]),
                    project(a, depth[1]),
                    project(a, depth[0]),
                ];
                if (depth[1] - depth[0]).abs() <= f64::EPSILON {
                    lines.push(vec![corners[0], corners[1]]);
                } else {
                    polygons.push(vec![corners.to_vec()]);
                }
            }
            if !polygons.is_empty() {
                Some(if polygons.len() == 1 {
                    Geometry::Polygon(polygons.remove(0))
                } else {
                    Geometry::MultiPolygon(polygons)
                })
            } else if !lines.is_empty() {
                Some(if lines.len() == 1 {
                    Geometry::LineString(lines.remove(0))
                } else {
                    Geometry::MultiLineString(lines)
                })
            } else {
                None
            }
        };

        if self.is_ellipse {
            let [lo_u, lo_v, hi_u, hi_v] = self.geometry.bounds()?;
            let center = [(lo_u + hi_u) * 0.5, (lo_v + hi_v) * 0.5];
            let radius = [(hi_u - lo_u) * 0.5, (hi_v - lo_v) * 0.5];
            let sliced_radius = radius[sliced_axis];
            if sliced_radius <= 0.0 {
                return None;
            }
            let normalized = (cut - center[sliced_axis]) / sliced_radius;
            if normalized.abs() > 1.0 {
                return None;
            }
            let half = radius[common_axis] * (1.0 - normalized * normalized).sqrt();
            return intervals_to_geometry(vec![[
                center[common_axis] - half,
                center[common_axis] + half,
            ]]);
        }

        match &self.geometry {
            Geometry::Point(point) => ((point[sliced_axis] - cut).abs() <= slab)
                .then(|| Geometry::Point(project(point[common_axis], depth[0]))),
            Geometry::MultiPoint(points) => {
                let points = points
                    .iter()
                    .filter(|point| (point[sliced_axis] - cut).abs() <= slab)
                    .map(|point| project(point[common_axis], depth[0]))
                    .collect::<Vec<_>>();
                (!points.is_empty()).then_some(Geometry::MultiPoint(points))
            }
            Geometry::LineString(points) => {
                projected_line_cross_section(points, sliced_axis, cut, depth, &project)
            }
            Geometry::MultiLineString(lines) => {
                let lines = lines
                    .iter()
                    .filter_map(|line| {
                        projected_line_cross_section(line, sliced_axis, cut, depth, &project)
                    })
                    .flat_map(|geometry| match geometry {
                        Geometry::Point(point) => vec![vec![point]],
                        Geometry::LineString(line) => vec![line],
                        Geometry::MultiLineString(lines) => lines,
                        _ => Vec::new(),
                    })
                    .collect::<Vec<_>>();
                (!lines.is_empty()).then_some(Geometry::MultiLineString(lines))
            }
            Geometry::Polygon(rings) => {
                intervals_to_geometry(polygon_cross_sections(rings, sliced_axis, cut))
            }
            Geometry::MultiPolygon(polygons) => intervals_to_geometry(
                polygons
                    .iter()
                    .flat_map(|rings| polygon_cross_sections(rings, sliced_axis, cut))
                    .collect(),
            ),
        }
    }
}
