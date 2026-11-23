use super::{geometry::Geometry, plane::Plane};
use newvolim_protocol::properties::ports::PropertySubjectAdapter;
use newvolim_protocol::{
    AnnotationSemantic, FinitePropertyNumber, OrthogonalPlane, PropertyAssignment, PropertyBag,
    PropertyBagEntry, PropertyKey, PropertyPatch, PropertyPatchOperation, PropertySubject,
    PropertyValue,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ANNOTATION_MEASUREMENT_NAMESPACE: &str = "measurement";
pub const ANNOTATION_METADATA_NAMESPACE: &str = "metadata";

impl PropertySubjectAdapter for Annotation {
    fn property_subject(&self) -> PropertySubject {
        PropertySubject::Annotation {
            annotation_id: self.id.to_string(),
        }
    }
}

impl Annotation {
    pub fn property_assignments(&self) -> Result<Vec<PropertyAssignment>, String> {
        let mut assignments = Vec::with_capacity(
            self.measurements.len() + self.metadata.len() + self.properties.len(),
        );
        for (key, value) in &self.measurements {
            let assignment = PropertyAssignment {
                key: PropertyKey::encode_legacy(ANNOTATION_MEASUREMENT_NAMESPACE, key)?,
                value: PropertyValue::Number(
                    FinitePropertyNumber::new(*value).map_err(str::to_owned)?,
                ),
                provenance: None,
            };
            assignment.validate().map_err(str::to_owned)?;
            assignments.push(assignment);
        }
        for (key, value) in &self.metadata {
            let assignment = PropertyAssignment {
                key: PropertyKey::encode_legacy(ANNOTATION_METADATA_NAMESPACE, key)?,
                value: PropertyValue::Text(value.clone()),
                provenance: None,
            };
            assignment.validate().map_err(str::to_owned)?;
            assignments.push(assignment);
        }
        self.properties.validate().map_err(str::to_owned)?;
        for (key, entry) in self.properties.iter() {
            if key.as_str().starts_with("measurement:") || key.as_str().starts_with("metadata:") {
                return Err("native properties cannot use reserved legacy namespaces".into());
            }
            assignments.push(PropertyAssignment {
                key: key.clone(),
                value: entry.value.clone(),
                provenance: entry.provenance.clone(),
            });
        }
        assignments.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(assignments)
    }

    /// Apply a validated patch to this annotation. Store adapters provide revision/CAS authority.
    pub fn apply_property_patch(&mut self, patch: &PropertyPatch) -> Result<bool, String> {
        patch.validate().map_err(str::to_owned)?;
        if patch.subject != self.property_subject() {
            return Err("property patch subject does not identify this annotation".into());
        }
        let mut next = self.clone();
        let mut changed = false;
        for operation in &patch.operations {
            match operation {
                PropertyPatchOperation::Set { assignment } => {
                    if let Some(decoded) = assignment
                        .key
                        .decode_legacy(ANNOTATION_MEASUREMENT_NAMESPACE)
                    {
                        let key = decoded?;
                        let PropertyValue::Number(value) = &assignment.value else {
                            return Err("annotation measurement properties must be numbers".into());
                        };
                        if assignment.provenance.is_some() {
                            return Err(
                                "legacy measurement properties cannot retain provenance; use a native key"
                                    .into(),
                            );
                        }
                        changed |= next.measurements.insert(key, value.get()) != Some(value.get());
                    } else if let Some(decoded) =
                        assignment.key.decode_legacy(ANNOTATION_METADATA_NAMESPACE)
                    {
                        let key = decoded?;
                        let PropertyValue::Text(value) = &assignment.value else {
                            return Err("annotation metadata properties must be text".into());
                        };
                        if assignment.provenance.is_some() {
                            return Err(
                                "legacy metadata properties cannot retain provenance; use a native key"
                                    .into(),
                            );
                        }
                        changed |= next.metadata.insert(key, value.clone()).as_ref() != Some(value);
                    } else {
                        if assignment.key.as_str().starts_with("measurement:")
                            || assignment.key.as_str().starts_with("metadata:")
                        {
                            return Err("legacy annotation property key is malformed".into());
                        }
                        let entry = PropertyBagEntry {
                            value: assignment.value.clone(),
                            provenance: assignment.provenance.clone(),
                        };
                        changed |= next
                            .properties
                            .insert(assignment.key.clone(), entry.clone())
                            .map_err(str::to_owned)?
                            .as_ref()
                            != Some(&entry);
                    }
                }
                PropertyPatchOperation::Remove { key } => {
                    if let Some(decoded) = key.decode_legacy(ANNOTATION_MEASUREMENT_NAMESPACE) {
                        changed |= next.measurements.remove(&decoded?).is_some();
                    } else if let Some(decoded) = key.decode_legacy(ANNOTATION_METADATA_NAMESPACE) {
                        changed |= next.metadata.remove(&decoded?).is_some();
                    } else {
                        if key.as_str().starts_with("measurement:")
                            || key.as_str().starts_with("metadata:")
                        {
                            return Err("legacy annotation property key is malformed".into());
                        }
                        changed |= next.properties.remove(key).is_some();
                    }
                }
            }
        }
        if changed {
            *self = next;
        }
        Ok(changed)
    }
}

fn is_xy_plane(plane: &OrthogonalPlane) -> bool {
    *plane == OrthogonalPlane::Xy
}

/// Exhaustive semantic content presented to projection and rendering adapters.
///
/// Renderers match this type instead of inspecting [`Annotation::semantic`] directly. Adding a
/// protocol semantic therefore makes this constructor fail to compile until the canonical
/// projection boundary has deliberately classified it, rather than silently falling through as
/// ordinary geometry in one renderer.
#[derive(Clone, Copy, Debug)]
pub enum AnnotationContent<'a> {
    Geometry(&'a Geometry),
    Landmark(&'a newvolim_protocol::LandmarkData),
    Graph(&'a newvolim_protocol::TraceGraphData),
    Box3d(&'a newvolim_protocol::Box3dData),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnnotationContentKind {
    Geometry,
    Landmark,
    Graph,
    Box3d,
}

/// The semantic role assigned by an annotation author or interchange adapter.
///
/// Roles from external formats are carried through even when ROZT does not create them itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum AnnotationRole {
    #[default]
    Annotation,
    Detection,
    Cell,
    Tile,
    TmaCore,
    Root,
}

/// One annotation: a geometry, the plane it is on, and what is known about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    /// Assigned by the server, stable for the life of the layer.
    #[serde(default)]
    pub id: u64,
    pub geometry: Geometry,
    /// ROZT's owning orthogonal plane. Formats without this extension decode as XY.
    #[serde(default, skip_serializing_if = "is_xy_plane")]
    pub orthogonal_plane: OrthogonalPlane,
    #[serde(default)]
    pub plane: Plane,
    /// How many *further* z planes this covers beyond `plane.z`. Zero is one
    /// plane, which is all common ROI interchange formats can say. See the module docs.
    #[serde(default)]
    pub z_extent: u32,
    /// Likewise for time.
    #[serde(default)]
    pub t_extent: u32,
    /// The classification label; derived class parts are separated by `": "`.
    #[serde(default)]
    pub label: String,
    /// The classification's colour, when the file gave one.
    #[serde(default)]
    pub class_color: Option<[u8; 3]>,
    /// The object's own name, shown instead of the class when present.
    #[serde(default)]
    pub name: Option<String>,
    /// The object's own colour, overriding the class's.
    #[serde(default)]
    pub color: Option<[u8; 3]>,
    #[serde(default)]
    pub object_type: AnnotationRole,
    #[serde(default)]
    pub locked: bool,
    /// An interchange adapter may store an ellipse as a polygon approximation. This marker keeps
    /// a round trip from flattening that distinction.
    #[serde(default)]
    pub is_ellipse: bool,
    /// A cell object's *second* geometry: the nucleus inside the membrane.
    ///
    /// Some cell-segmentation formats provide both. The nucleus is drawn as an inner outline and
    /// retained for round trips.
    #[serde(default)]
    pub nucleus: Option<Geometry>,
    /// A TMA core the grid has but the slide does not.
    #[serde(default)]
    pub missing: bool,
    #[serde(default)]
    pub measurements: BTreeMap<String, f64>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Native typed properties. Legacy interchange measurements and metadata remain in their exact
    /// maps above; this bag is reserved for new typed writes which cannot be represented there
    /// without losing value kind or provenance.
    #[serde(default, skip_serializing_if = "PropertyBag::is_empty")]
    pub properties: PropertyBag,
    /// Namespaced interchange payload which ROZT does not interpret. Importers place their
    /// lossless foreign members below a format-specific key so native property and
    /// geometry code never mistakes foreign operational data for editable assertions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub foreign: BTreeMap<String, serde_json::Value>,
    /// The annotation this is a child of, when the file had a hierarchy.
    #[serde(default)]
    pub parent: Option<u64>,
    /// An external stable UUID, preserved so a round trip does not renumber objects.
    #[serde(default)]
    pub uuid: Option<String>,
    /// The width this shape's outline covers, in the world's own pixels.
    ///
    /// `None` is a *geometric* line — a mathematical curve of no area, which is
    /// what GeoJSON means by a `LineString`. `Some(w)` is a **stroke**:
    /// the region within `w / 2` of the path, which is what a brush produces and
    /// what a pixel classifier trains on.
    ///
    /// The distinction is the whole reason this is an `Option` rather than a
    /// width defaulting to zero. A scribble asserts something about the pixels
    /// it covers and nothing about any other pixel — that is *partial*
    /// supervision, and it is what a closed region cannot express, because a
    /// closed region implies background outside it. Storing the path and its
    /// width rather than a painted mask keeps the assertion resolution-free:
    /// whoever rasterises does so at the level they train at, instead of
    /// inheriting whatever zoom the curator happened to be at.
    #[serde(default)]
    pub stroke_width: Option<f64>,
    /// This shape asserts that **everything inside it is annotated**.
    ///
    /// Without such an assertion a trainer cannot interpret an uncovered pixel.
    /// Sparse is the safe default — a scribble says something about the pixels
    /// it covers and nothing about any other — but a model that never sees a
    /// negative learns nothing, so somewhere the curator has to be able to say
    /// "in *this* box I marked every one". Inside such a shape, uncovered means
    /// background; outside every one of them, uncovered means unexamined.
    ///
    /// A region rather than a per-layer flag because one image is routinely both:
    /// a few exhaustively-labelled crops, and casual scribbles elsewhere.
    #[serde(default)]
    pub dense_region: bool,
    /// ROZT's typed authority for specialized observations.  `geometry` and `plane` remain a
    /// compatibility projection for older and geometry-only readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic: Option<AnnotationSemantic>,
}

impl Annotation {
    pub fn content(&self) -> AnnotationContent<'_> {
        match self.semantic.as_ref() {
            None => AnnotationContent::Geometry(&self.geometry),
            Some(AnnotationSemantic::Landmark(value)) => AnnotationContent::Landmark(value),
            Some(AnnotationSemantic::Graph(value)) => AnnotationContent::Graph(value),
            Some(AnnotationSemantic::Box3d(value)) => AnnotationContent::Box3d(value),
        }
    }

    pub fn point(x: f64, y: f64, plane: Plane) -> Self {
        Self {
            geometry: Geometry::Point([x, y]),
            plane,
            ..Self::default()
        }
    }

    pub fn rect(x0: f64, y0: f64, x1: f64, y1: f64, plane: Plane) -> Self {
        Self {
            geometry: Geometry::rect(x0, y0, x1, y1),
            plane,
            ..Self::default()
        }
    }

    pub fn is_point(&self) -> bool {
        self.geometry.is_puncta()
    }
    pub fn bounds(&self) -> Option<[f64; 4]> {
        self.geometry.bounds()
    }
    pub fn z_range(&self) -> (i32, i32) {
        (self.plane.z, self.plane.z + self.z_extent as i32)
    }

    pub fn at_plane(&self, z: i32, t: i32) -> bool {
        let (z0, z1) = self.z_range();
        z >= z0 && z <= z1 && t >= self.plane.t && t <= self.plane.t + self.t_extent as i32
    }

    pub fn at_orthogonal_plane(&self, plane: OrthogonalPlane, cut: i32, t: i32) -> bool {
        self.orthogonal_plane == plane && self.at_plane(cut, t)
    }

    pub fn contains(&self, x: f64, y: f64, pad: f64) -> bool {
        self.geometry.contains(x, y, pad)
    }
    pub fn effective_color(&self) -> Option<[u8; 3]> {
        self.color.or(self.class_color)
    }

    pub fn display_name(&self) -> &str {
        match self.name.as_deref() {
            Some(name) if !name.is_empty() => name,
            _ => &self.label,
        }
    }

    pub fn geometry_in_orthogonal_plane(
        &self,
        target: OrthogonalPlane,
        cut: f64,
        t: i32,
        slab: f64,
    ) -> Option<Geometry> {
        project_geometry_in_orthogonal_plane(self, target, cut, t, slab)
    }
}

impl Default for Annotation {
    fn default() -> Self {
        Self {
            id: 0,
            geometry: Geometry::Point([0.0, 0.0]),
            orthogonal_plane: OrthogonalPlane::Xy,
            plane: Plane::default(),
            z_extent: 0,
            t_extent: 0,
            label: String::new(),
            class_color: None,
            name: None,
            color: None,
            object_type: AnnotationRole::Annotation,
            locked: false,
            is_ellipse: false,
            nucleus: None,
            missing: false,
            measurements: BTreeMap::new(),
            metadata: BTreeMap::new(),
            properties: PropertyBag::default(),
            foreign: BTreeMap::new(),
            parent: None,
            uuid: None,
            stroke_width: None,
            dense_region: false,
            semantic: None,
        }
    }
}

use super::slice_geometry::{
    graph_slice_geometry, polygon_cross_sections, projected_line_cross_section,
};
use newvolim_protocol::LandmarkPosition;

/// Projects canonical annotation content into an orthogonal slice without owning annotation
/// state. Keeping this adapter separate makes projection policy replaceable while all inherent
/// annotation behavior remains with the type definition.
fn project_geometry_in_orthogonal_plane(
    annotation: &Annotation,
    target: OrthogonalPlane,
    cut: f64,
    t: i32,
    slab: f64,
) -> Option<Geometry> {
    match annotation.content() {
        AnnotationContent::Box3d(bounds) => {
            if t != annotation.plane.t { return None; }
            return super::box3d::slice_geometry(bounds.corners(), target, cut);
        }
        AnnotationContent::Graph(graph) => {
            if t != annotation.plane.t {
                return None;
            }
            return graph_slice_geometry(graph, target, cut, slab);
        }
        AnnotationContent::Landmark(landmark) => {
            if !landmark.enabled || t != annotation.plane.t {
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
    if t < annotation.plane.t || t > annotation.plane.t + annotation.t_extent as i32 {
        return None;
    }
    if target == annotation.orthogonal_plane {
        return annotation
            .at_plane(cut.round() as i32, t)
            .then(|| annotation.geometry.clone());
    }

    let source = annotation.orthogonal_plane.frame();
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
        annotation.plane.z as f64,
        annotation.plane.z as f64 + annotation.z_extent as f64,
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

    if annotation.is_ellipse {
        let [lo_u, lo_v, hi_u, hi_v] = annotation.geometry.bounds()?;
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

    match &annotation.geometry {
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
