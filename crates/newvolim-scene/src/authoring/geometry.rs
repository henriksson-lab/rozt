// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

/// A world-pixel coordinate pair, `[x, y]`.
///
/// x and y only: z and t are properties of the *plane* an annotation sits on,
/// which is how both QuPath and OME-XML model them, and mixing them into the
/// coordinate list is what makes a geometry stop being GeoJSON.
pub type Point = [f64; 2];

/// One closed ring of a polygon.
pub type Ring = Vec<Point>;

/// The geometry of one annotation, in world pixels.
///
/// Serialises as an RFC 7946 geometry object — `{"type": …, "coordinates": …}`
/// — so the wire form between server and client is already the on-disk form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "coordinates")]
pub enum Geometry {
    Point(Point),
    MultiPoint(Vec<Point>),
    LineString(Vec<Point>),
    MultiLineString(Vec<Vec<Point>>),
    /// Ring 0 is the exterior; every further ring is a hole. This is the one
    /// thing OME-XML cannot represent, and the reason it was not chosen.
    Polygon(Vec<Ring>),
    MultiPolygon(Vec<Vec<Ring>>),
}
