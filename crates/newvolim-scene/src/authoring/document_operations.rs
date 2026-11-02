use super::{Annotation, AnnotationContent, Geometry, Plane};
use newvolim_protocol::{AnnotationSemantic, OrthogonalPlane};

impl Annotation {
    /// The one exhaustive boundary between persisted annotation semantics and display adapters.
    pub fn content(&self) -> AnnotationContent<'_> {
        match self.semantic.as_ref() {
            None => AnnotationContent::Geometry(&self.geometry),
            Some(AnnotationSemantic::Landmark(landmark)) => AnnotationContent::Landmark(landmark),
            Some(AnnotationSemantic::Graph(graph)) => AnnotationContent::Graph(graph),
        }
    }

    /// A point at `(x, y)` on one plane.
    pub fn point(x: f64, y: f64, plane: Plane) -> Self {
        Annotation {
            geometry: Geometry::Point([x, y]),
            plane,
            ..Default::default()
        }
    }

    /// An axis-aligned rectangle on one plane.
    pub fn rect(x0: f64, y0: f64, x1: f64, y1: f64, plane: Plane) -> Self {
        Annotation {
            geometry: Geometry::rect(x0, y0, x1, y1),
            plane,
            ..Default::default()
        }
    }

    /// A geometry with no area — a marker rather than a region.
    pub fn is_point(&self) -> bool {
        self.geometry.is_puncta()
    }

    /// `[x0, y0, x1, y1]` in world pixels.
    pub fn bounds(&self) -> Option<[f64; 4]> {
        self.geometry.bounds()
    }

    /// The z planes this covers, inclusive.
    pub fn z_range(&self) -> (i32, i32) {
        (self.plane.z, self.plane.z + self.z_extent as i32)
    }

    /// Is this drawn at plane `z`, frame `t`?
    ///
    /// Exact rather than padded: a slice view interpolates between planes, but
    /// frame 4 of a series is a different picture, not a nearby one — and a
    /// shape's z span is something the user set, not something to fuzz.
    pub fn at_plane(&self, z: i32, t: i32) -> bool {
        let (z0, z1) = self.z_range();
        z >= z0 && z <= z1 && t >= self.plane.t && t <= self.plane.t + self.t_extent as i32
    }

    /// Whether this annotation belongs to the requested orthogonal slice. The stored `plane.z`
    /// is the owning plane's cut coordinate; its historical name remains part of the wire schema.
    pub fn at_orthogonal_plane(&self, plane: OrthogonalPlane, cut: i32, t: i32) -> bool {
        self.orthogonal_plane == plane && self.at_plane(cut, t)
    }

    /// Is `(x, y)` inside, allowing `pad` world pixels of slack?
    pub fn contains(&self, x: f64, y: f64, pad: f64) -> bool {
        self.geometry.contains(x, y, pad)
    }

    /// The colour to draw this in: the object's own, then its class's.
    pub fn effective_color(&self) -> Option<[u8; 3]> {
        self.color.or(self.class_color)
    }

    /// What to show as this object's identity: its own name, else its class.
    ///
    /// The two are different things — a name identifies *this* object, a class
    /// says what kind it is — but a list needs one string, and a named object is
    /// named for a reason.
    pub fn display_name(&self) -> &str {
        match self.name.as_deref() {
            Some(name) if !name.is_empty() => name,
            _ => &self.label,
        }
    }
}
