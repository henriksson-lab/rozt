use crate::{
    error::SceneError,
    geometry_math::{cross, dot},
    identity::PhysicalVec3,
    render_annotation_geometry::AnnotationGeometry,
    transform::LayerTransform,
};

impl AnnotationGeometry {
    /// Transport a physical source annotation through its image instance, keeping
    /// the stored source geometry unchanged. Vectors use no translation.
    pub fn mapped_between_images(&self, source: LayerTransform, target: LayerTransform) -> Self {
        let point = |p| target.voxel_to_world(source.world_to_voxel(p));
        let vector = |v| target.voxel_direction_to_world(source.world_direction_to_voxel(v));
        match self {
            Self::Point(p) => Self::Point(point(*p)),
            Self::Polyline(p) => Self::Polyline(p.iter().copied().map(point).collect()),
            Self::Polygon(p) => Self::Polygon(p.iter().copied().map(point).collect()),
            Self::TriangleMesh {
                vertices,
                triangles,
                wireframe,
            } => Self::TriangleMesh {
                vertices: vertices.iter().copied().map(point).collect(),
                triangles: triangles.clone(),
                wireframe: *wireframe,
            },
            // Dataset-instance mapping remains an owning layer transform. A rigid mesh placement
            // cannot encode an arbitrary anisotropic affine map without corrupting its normals.
            Self::MeshAsset(asset) => Self::MeshAsset(asset.clone()),
            Self::MeshAssets(assets) => Self::MeshAssets(assets.clone()),
            Self::Rectangle { center, half_axes } => Self::Rectangle {
                center: point(*center),
                half_axes: half_axes.map(vector),
            },
            Self::Ellipse { center, radii } => Self::Ellipse {
                center: point(*center),
                radii: radii.map(vector),
            },
        }
    }

    pub fn validate(&self) -> Result<(), SceneError> {
        let points: &[PhysicalVec3] = match self {
            Self::Point(point) => std::slice::from_ref(point),
            Self::Polyline(points) => {
                if points.len() < 2 {
                    return Err(SceneError::TooFewAnnotationPoints);
                }
                points
            }
            Self::Polygon(points) => {
                if points.len() < 3 {
                    return Err(SceneError::TooFewAnnotationPoints);
                }
                points
            }
            Self::TriangleMesh {
                vertices,
                triangles,
                ..
            } => {
                if vertices.len() < 3
                    || vertices.len() > 4_096
                    || triangles.is_empty()
                    || triangles.len() > 1_024
                {
                    return Err(SceneError::InvalidAnnotationMesh);
                }
                for face in triangles {
                    if face.iter().any(|&i| i as usize >= vertices.len())
                        || face[0] == face[1]
                        || face[1] == face[2]
                        || face[0] == face[2]
                    {
                        return Err(SceneError::InvalidAnnotationMesh);
                    }
                    let a = vertices[face[0] as usize];
                    let b = vertices[face[1] as usize];
                    let c = vertices[face[2] as usize];
                    let ab = std::array::from_fn(|i| b[i] - a[i]);
                    let ac = std::array::from_fn(|i| c[i] - a[i]);
                    let normal = cross(ab, ac);
                    let area = dot(normal, normal);
                    if !area.is_finite() || area <= 0.0 {
                        return Err(SceneError::InvalidAnnotationMesh);
                    }
                }
                vertices
            }
            Self::MeshAsset(asset) => {
                asset.validate().map_err(SceneError::InvalidMeshAsset)?;
                return Ok(());
            }
            Self::MeshAssets(assets) => {
                if assets.is_empty() ||assets.len()>64 {return Err(SceneError::InvalidMeshAsset("a logical mesh requires1..64 bounded asset parts".into()));}
                for asset in assets {asset.validate().map_err(SceneError::InvalidMeshAsset)?;}
                let first=&assets[0];
                if assets.iter().any(|a|(a.wireframe,a.smooth_shading,a.two_sided)!=(first.wireframe,first.smooth_shading,first.two_sided)) {
                    return Err(SceneError::InvalidMeshAsset("logical mesh parts must share presentation flags".into()));
                }
                return Ok(());
            }
            Self::Rectangle { center, half_axes }
            | Self::Ellipse {
                center,
                radii: half_axes,
            } => {
                if half_axes
                    .iter()
                    .any(|axis| dot(*axis, *axis) <= f64::EPSILON)
                    || dot(
                        cross(half_axes[0], half_axes[1]),
                        cross(half_axes[0], half_axes[1]),
                    ) <= f64::EPSILON
                {
                    return Err(SceneError::InvalidAnnotationBasis);
                }
                // Validation below also rejects non-finite components in the centre and axes.
                // Keeping this slice avoids allocating merely to validate a persisted ROI.
                let _ = center;
                half_axes
            }
        };
        if points.iter().flatten().any(|value| !value.is_finite())
            || matches!(self, Self::Rectangle { center, .. } | Self::Ellipse { center, .. }
                if center.iter().any(|value| !value.is_finite()))
        {
            return Err(SceneError::InvalidAnnotationCoordinate);
        }
        Ok(())
    }
}
