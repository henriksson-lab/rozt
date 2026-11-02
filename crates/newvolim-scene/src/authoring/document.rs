// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnnotationContentKind {
    Geometry,
    Landmark,
    Graph,
}

/// What kind of object this is, in QuPath's vocabulary.
///
/// Carried through even for the kinds this viewer does not itself create, so a
/// file that came from QuPath goes back unchanged rather than having every
/// detection turned into an annotation on the way through.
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
    /// ROZT's owning orthogonal plane. QuPath omits this extension and therefore decodes as XY.
    #[serde(default, skip_serializing_if = "is_xy_plane")]
    pub orthogonal_plane: OrthogonalPlane,
    #[serde(default)]
    pub plane: Plane,
    /// How many *further* z planes this covers beyond `plane.z`. Zero is one
    /// plane, which is all QuPath and OME-XML can say. See the module docs.
    #[serde(default)]
    pub z_extent: u32,
    /// Likewise for time.
    #[serde(default)]
    pub t_extent: u32,
    /// The classification, as QuPath's `PathClass`: a derived class is written
    /// with `": "` between its parts, which is how QuPath itself renders one.
    #[serde(default)]
    pub label: String,
    /// The classification's colour, when the file gave one.
    #[serde(default)]
    pub class_color: Option<[u8; 3]>,
    /// The object's own name, which QuPath shows instead of the class.
    #[serde(default)]
    pub name: Option<String>,
    /// The object's own colour, overriding the class's.
    #[serde(default)]
    pub color: Option<[u8; 3]>,
    #[serde(default)]
    pub object_type: AnnotationRole,
    #[serde(default)]
    pub locked: bool,
    /// QuPath draws this as an ellipse; the geometry is its polygon
    /// approximation. Kept so a round trip through here does not flatten it.
    #[serde(default)]
    pub is_ellipse: bool,
    /// A cell object's *second* geometry: the nucleus inside the membrane.
    ///
    /// QuPath's cell segmentation produces both, and a file that has been
    /// through a viewer that only knew about one of them has lost half of every
    /// cell. Drawn as an inner outline, and written back where it came from.
    #[serde(default)]
    pub nucleus: Option<Geometry>,
    /// A TMA core the grid has but the slide does not.
    #[serde(default)]
    pub missing: bool,
    #[serde(default)]
    pub measurements: BTreeMap<String, f64>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// The annotation this is a child of, when the file had a hierarchy.
    #[serde(default)]
    pub parent: Option<u64>,
    /// QuPath's own UUID, preserved so a round trip does not renumber objects.
    #[serde(default)]
    pub uuid: Option<String>,
    /// The width this shape's outline covers, in the world's own pixels.
    ///
    /// `None` is a *geometric* line — a mathematical curve of no area, which is
    /// what QuPath and GeoJSON mean by a `LineString`. `Some(w)` is a **stroke**:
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
    /// compatibility projection for QuPath and older readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic: Option<AnnotationSemantic>,
}
