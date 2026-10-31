//! Calibrated mapping between a reference viewer grid and one source pyramid level.

use newvolim_protocol::{LayerTransformValue, OrthogonalPlane};
use newvolim_scene::LayerTransform;

pub trait VoxelToWorld: Copy {
    fn map_voxel_to_world(self, voxel: [f64; 3]) -> [f64; 3];
}

impl VoxelToWorld for LayerTransform {
    fn map_voxel_to_world(self, voxel: [f64; 3]) -> [f64; 3] {
        self.voxel_to_world(voxel)
    }
}

impl VoxelToWorld for LayerTransformValue {
    fn map_voxel_to_world(self, voxel: [f64; 3]) -> [f64; 3] {
        self.voxel_to_world(voxel)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine3(pub [[f64; 4]; 3]);

impl Affine3 {
    pub fn from_layer_transform(transform: impl VoxelToWorld) -> Self {
        let origin = transform.map_voxel_to_world([0.0; 3]);
        let columns: [[f64; 3]; 3] = std::array::from_fn(|axis| {
            let mut point = [0.0; 3];
            point[axis] = 1.0;
            let world = transform.map_voxel_to_world(point);
            std::array::from_fn(|component| world[component] - origin[component])
        });
        Self(std::array::from_fn(|row| {
            [
                columns[0][row],
                columns[1][row],
                columns[2][row],
                origin[row],
            ]
        }))
    }

    pub fn transform_point(self, point: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|row| {
            self.0[row][3]
                + (0..3)
                    .map(|column| self.0[row][column] * point[column])
                    .sum::<f64>()
        })
    }

    pub fn inverse(self) -> Option<Self> {
        let m = self.0;
        let determinant = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
        if !determinant.is_finite() || determinant.abs() < 1e-15 {
            return None;
        }
        let inverse = [
            [
                (m[1][1] * m[2][2] - m[1][2] * m[2][1]) / determinant,
                (m[0][2] * m[2][1] - m[0][1] * m[2][2]) / determinant,
                (m[0][1] * m[1][2] - m[0][2] * m[1][1]) / determinant,
            ],
            [
                (m[1][2] * m[2][0] - m[1][0] * m[2][2]) / determinant,
                (m[0][0] * m[2][2] - m[0][2] * m[2][0]) / determinant,
                (m[0][2] * m[1][0] - m[0][0] * m[1][2]) / determinant,
            ],
            [
                (m[1][0] * m[2][1] - m[1][1] * m[2][0]) / determinant,
                (m[0][1] * m[2][0] - m[0][0] * m[2][1]) / determinant,
                (m[0][0] * m[1][1] - m[0][1] * m[1][0]) / determinant,
            ],
        ];
        let translation = [m[0][3], m[1][3], m[2][3]];
        Some(Self(std::array::from_fn(|row| {
            [
                inverse[row][0],
                inverse[row][1],
                inverse[row][2],
                -inverse[row]
                    .iter()
                    .zip(translation)
                    .map(|(coefficient, value)| coefficient * value)
                    .sum::<f64>(),
            ]
        })))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PlaneLayerMapping {
    reference_to_world: Affine3,
    world_to_reference: Affine3,
    source_to_world: Affine3,
    world_to_source: Affine3,
}

impl PlaneLayerMapping {
    pub fn new(reference: impl VoxelToWorld, source_to_world: [[f64; 4]; 3]) -> Option<Self> {
        let reference_to_world = Affine3::from_layer_transform(reference);
        let source_to_world = Affine3(source_to_world);
        Some(Self {
            world_to_reference: reference_to_world.inverse()?,
            world_to_source: source_to_world.inverse()?,
            reference_to_world,
            source_to_world,
        })
    }

    pub fn reference_to_source(self, point: [f64; 3]) -> [f64; 3] {
        self.world_to_source
            .transform_point(self.reference_to_world.transform_point(point))
    }

    pub fn source_to_reference(self, point: [f64; 3]) -> [f64; 3] {
        self.world_to_reference
            .transform_point(self.source_to_world.transform_point(point))
    }

    /// Source-space bounds and cut for one reference plane viewport. A source plane route can
    /// represent in-plane rotation/scale/translation, but not an oblique slice whose source cut
    /// changes across the viewport.
    pub fn source_plane_bounds(
        self,
        plane: OrthogonalPlane,
        bounds: [f64; 4],
        cut: f64,
    ) -> Result<([f64; 4], f64), &'static str> {
        let (h, v, c) = plane.axes();
        let points = [
            [bounds[0], bounds[1]],
            [bounds[2], bounds[1]],
            [bounds[0], bounds[3]],
            [bounds[2], bounds[3]],
        ]
        .map(|point| {
            let mut reference = [0.0; 3];
            reference[h] = point[0];
            reference[v] = point[1];
            reference[c] = cut;
            self.reference_to_source(reference)
        });
        let source_cut = points.iter().map(|point| point[c]).sum::<f64>() / 4.0;
        if points
            .iter()
            .any(|point| (point[c] - source_cut).abs() > 1e-4)
        {
            return Err("an image placement tilts this source through the selected plane");
        }
        Ok((
            [
                points
                    .iter()
                    .map(|point| point[h])
                    .fold(f64::INFINITY, f64::min),
                points
                    .iter()
                    .map(|point| point[v])
                    .fold(f64::INFINITY, f64::min),
                points
                    .iter()
                    .map(|point| point[h])
                    .fold(f64::NEG_INFINITY, f64::max),
                points
                    .iter()
                    .map(|point| point[v])
                    .fold(f64::NEG_INFINITY, f64::max),
            ],
            source_cut,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_scene::RigidPlacement;

    #[test]
    fn translated_scaled_and_in_plane_rotated_sources_round_trip() {
        let reference = LayerTransform::IDENTITY;
        let placement = RigidPlacement::new(
            [
                0.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            [10.0, 20.0, 0.0],
        )
        .unwrap();
        let source = LayerTransform::new([2.0, 3.0, 1.0], [0.0; 3])
            .unwrap()
            .with_placement(placement)
            .unwrap();
        let mapping =
            PlaneLayerMapping::new(reference, Affine3::from_layer_transform(source).0).unwrap();
        let point = [3.0, 4.0, 5.0];
        let displayed = mapping.source_to_reference(point);
        let restored = mapping.reference_to_source(displayed);
        assert!(restored
            .iter()
            .zip(point)
            .all(|(a, b)| (a - b).abs() < 1e-9));
        assert!(mapping
            .source_plane_bounds(OrthogonalPlane::Xy, [0.0, 0.0, 100.0, 100.0], 5.0)
            .is_ok());
    }

    #[test]
    fn oblique_source_is_rejected_instead_of_drawing_a_false_slice() {
        let half = std::f64::consts::FRAC_1_SQRT_2;
        let source = LayerTransform::IDENTITY
            .with_placement(RigidPlacement::new([half, 0.0, 0.0, half], [0.0; 3]).unwrap())
            .unwrap();
        let mapping = PlaneLayerMapping::new(
            LayerTransform::IDENTITY,
            Affine3::from_layer_transform(source).0,
        )
        .unwrap();
        assert!(mapping
            .source_plane_bounds(OrthogonalPlane::Xy, [0.0, 0.0, 10.0, 10.0], 2.0)
            .is_err());
    }
}
