use crate::{identity::PhysicalVec3, MeshAsset};
use serde::{Deserialize, Serialize};

/// Backend-neutral geometry. Coordinates are physical `[x, y, z]`, so an overlay never silently
/// treats anisotropic voxels as cubic.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum AnnotationGeometry {
    Point(PhysicalVec3),
    Polyline(Vec<PhysicalVec3>),
    Polygon(Vec<PhysicalVec3>),
    /// Explicit surface topology in physical XYZ. Omitted faces retain tears and holes.
    TriangleMesh {
        vertices: Vec<PhysicalVec3>,
        triangles: Vec<[u32; 3]>,
        #[serde(default)]
        wireframe: bool,
    },
    /// Large immutable indexed geometry stored as a dataset asset. Render adapters resolve this
    /// reference through the opened dataset source; it must never expand into sparse primitives.
    MeshAsset(MeshAsset),
    /// A planar rectangle specified in physical space by its centre and two half-edge vectors.
    /// The vectors need not be axis-aligned, which keeps oblique ROIs correct for anisotropic
    /// volumes.
    Rectangle {
        center: PhysicalVec3,
        half_axes: [PhysicalVec3; 2],
    },
    /// A planar ellipse specified in physical space by its centre and two radius vectors.
    Ellipse {
        center: PhysicalVec3,
        radii: [PhysicalVec3; 2],
    },
}
