//! Calibrated mapping between a reference viewer grid and one source pyramid level.

use newvolim_protocol::{LayerTransformValue, OrthogonalPlane, ProfileChannel};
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

    #[test]
    fn pyramid_level_hysteresis_prevents_boundary_thrashing() {
        let levels = [[4096, 4096, 1], [2048, 2048, 1], [1024, 1024, 1]];
        let shape = levels[0];
        let viewport = [512, 512];
        assert_eq!(
            plane_tile_level_hysteretic(
                OrthogonalPlane::Xy,
                shape,
                &levels,
                viewport,
                2.01,
                [1.0; 3],
                Some(2),
            ),
            2,
            "a tiny zoom across the boundary retains the resident coarse level"
        );
        assert_eq!(
            plane_tile_level_hysteretic(
                OrthogonalPlane::Xy,
                shape,
                &levels,
                viewport,
                2.4,
                [1.0; 3],
                Some(2),
            ),
            1,
            "sufficient undersampling admits the finer level"
        );
        assert_eq!(
            plane_tile_level_hysteretic(
                OrthogonalPlane::Xy,
                shape,
                &levels,
                viewport,
                1.95,
                [1.0; 3],
                Some(1),
            ),
            1,
            "zooming back across the same boundary does not immediately oscillate"
        );
        assert_eq!(
            plane_tile_level_hysteretic(
                OrthogonalPlane::Xy,
                shape,
                &levels,
                viewport,
                1.6,
                [1.0; 3],
                Some(1),
            ),
            2,
            "enough coarse-level headroom eventually admits the coarser level"
        );
    }

    #[test]
    fn colocated_pyramids_follow_the_admitted_intensity_level() {
        let levels = [[4096, 4096, 64], [2048, 2048, 32], [1024, 1024, 16]];
        for (reference_level, reference_shape) in levels.iter().copied().enumerate() {
            assert_eq!(
                pyramid_level_matching_reference(
                    OrthogonalPlane::Xy,
                    levels[0],
                    reference_shape,
                    levels[0],
                    &levels,
                ),
                reference_level
            );
        }
    }

    #[test]
    fn sparse_label_pyramid_never_transitions_coarser_than_intensity() {
        let intensity = [[4096, 4096, 64], [2048, 2048, 32], [1024, 1024, 16]];
        let labels = [[4096, 4096, 64], [1024, 1024, 16]];
        assert_eq!(
            pyramid_level_matching_reference(
                OrthogonalPlane::Xy,
                intensity[0],
                intensity[1],
                labels[0],
                &labels,
            ),
            0,
            "a quarter-resolution label level is too coarse for half-resolution intensity"
        );
        assert_eq!(
            pyramid_level_matching_reference(
                OrthogonalPlane::Xy,
                intensity[0],
                intensity[2],
                labels[0],
                &labels,
            ),
            1,
            "the label changes exactly when the admitted intensity reaches that density"
        );
    }

    #[test]
    fn matching_reference_respects_both_visible_axes() {
        let reference_shape0 = [4096, 2048, 64];
        let reference_level = [1024, 1024, 64];
        let label_shape0 = [2048, 2048, 64];
        let label_levels = [
            [2048, 2048, 64],
            [1024, 1024, 64],
            [512, 1024, 64],
            [512, 512, 64],
        ];
        assert_eq!(
            pyramid_level_matching_reference(
                OrthogonalPlane::Xy,
                reference_shape0,
                reference_level,
                label_shape0,
                &label_levels,
            ),
            2,
            "the final level is rejected because it undersamples the vertical axis"
        );
    }

    #[test]
    fn intensity_hysteresis_is_the_single_label_transition_clock() {
        let intensity = [[4096, 4096, 1], [2048, 2048, 1], [1024, 1024, 1]];
        let labels = [[4096, 4096, 1], [1024, 1024, 1]];
        let label_level = |zoom| {
            let admitted = plane_tile_level_hysteretic(
                OrthogonalPlane::Xy,
                intensity[0],
                &intensity,
                [512, 512],
                zoom,
                [1.0; 3],
                Some(2),
            );
            pyramid_level_matching_reference(
                OrthogonalPlane::Xy,
                intensity[0],
                intensity[admitted],
                labels[0],
                &labels,
            )
        };
        assert_eq!(label_level(2.01), label_level(2.08));
    }
}

pub fn adaptive_plane_tile_edge(source_to_physical_scale: [f64; 2]) -> u32 {
    let scale = source_to_physical_scale
        .into_iter()
        .filter(|value| value.is_finite() && *value > 0.0)
        .fold(1.0_f64, f64::max);
    ((512.0 / scale).ceil().clamp(64.0, 512.0) as u32)
        .next_power_of_two()
        .min(512)
}

/// Scale every profile channel independently so its largest finite intensity is one.
pub fn normalize_profile_channels(channels: &mut [ProfileChannel]) {
    for channel in channels {
        let maximum = channel
            .values
            .iter()
            .copied()
            .filter(|value| value.is_finite())
            .fold(f32::NEG_INFINITY, f32::max);
        if maximum.is_finite() && maximum > 0.0 {
            for value in &mut channel.values {
                *value /= maximum;
            }
        }
    }
}

pub fn xy_tile_level(
    shape0: [u32; 3],
    levels: &[[u32; 3]],
    physical_size: [u32; 2],
    zoom: f64,
) -> usize {
    plane_tile_level(
        OrthogonalPlane::Xy,
        shape0,
        levels,
        physical_size,
        zoom,
        [1.0; 3],
    )
}

pub fn plane_tile_level(
    plane: OrthogonalPlane,
    shape0: [u32; 3],
    levels: &[[u32; 3]],
    physical_size: [u32; 2],
    zoom: f64,
    spacing_xyz: [f64; 3],
) -> usize {
    plane_tile_level_hysteretic(
        plane,
        shape0,
        levels,
        physical_size,
        zoom,
        spacing_xyz,
        None,
    )
}

pub fn plane_tile_level_hysteretic(
    plane: OrthogonalPlane,
    shape0: [u32; 3],
    levels: &[[u32; 3]],
    physical_size: [u32; 2],
    zoom: f64,
    spacing_xyz: [f64; 3],
    previous: Option<usize>,
) -> usize {
    const MARGIN: f64 = 1.15;
    let (h_axis, v_axis, _) = plane.axes();
    let projected_extent = [
        shape0[h_axis].max(1) as f64 * spacing_xyz[h_axis].max(f64::EPSILON),
        shape0[v_axis].max(1) as f64 * spacing_xyz[v_axis].max(f64::EPSILON),
    ];
    let physical_fit = (physical_size[0] as f64 / projected_extent[0])
        .min(physical_size[1] as f64 / projected_extent[1]);
    let required = [
        projected_extent[0] * physical_fit * zoom,
        projected_extent[1] * physical_fit * zoom,
    ];
    let ideal = levels
        .iter()
        .enumerate()
        .filter(|(_, shape)| {
            shape[h_axis] as f64 >= required[0] && shape[v_axis] as f64 >= required[1]
        })
        .map(|(index, _)| index)
        .last()
        .unwrap_or(0);
    let Some(previous) = previous.filter(|level| *level < levels.len()) else {
        return ideal;
    };
    if ideal == previous {
        return ideal;
    }
    let capacity = |level: usize| {
        (levels[level][h_axis] as f64 / required[0].max(f64::EPSILON))
            .min(levels[level][v_axis] as f64 / required[1].max(f64::EPSILON))
    };
    if ideal < previous {
        // Zooming in: tolerate slight undersampling to avoid oscillation, but never indefinitely.
        if capacity(previous) <= 1.0 / MARGIN {
            ideal
        } else {
            previous
        }
    } else if capacity(ideal) >= MARGIN {
        // Zooming out: require useful headroom before replacing finer resident pixels.
        ideal
    } else {
        previous
    }
}

/// Choose a level in `target_levels` that matches an already-admitted reference-pyramid level.
///
/// The reference level is selected with camera hysteresis by the plane controller. Deriving every
/// colocated label level from that admitted level gives intensity and labels one transition clock:
/// a tiny zoom change cannot independently move the labels to another pyramid level. Pyramids do
/// not need the same number of levels. The selected target is the coarsest level that is at least
/// as dense as the reference along both displayed axes, so labels never become blurrier than the
/// intensity image solely because their pyramid has different level spacing.
pub fn pyramid_level_matching_reference(
    plane: OrthogonalPlane,
    reference_shape0: [u32; 3],
    reference_level_shape: [u32; 3],
    target_shape0: [u32; 3],
    target_levels: &[[u32; 3]],
) -> usize {
    let (h_axis, v_axis, _) = plane.axes();
    let density = |shape: [u32; 3], shape0: [u32; 3], axis: usize| {
        f64::from(shape[axis]) / f64::from(shape0[axis].max(1))
    };
    let reference_density = [
        density(reference_level_shape, reference_shape0, h_axis),
        density(reference_level_shape, reference_shape0, v_axis),
    ];

    target_levels
        .iter()
        .enumerate()
        .filter(|(_, shape)| {
            density(**shape, target_shape0, h_axis) + f64::EPSILON >= reference_density[0]
                && density(**shape, target_shape0, v_axis) + f64::EPSILON >= reference_density[1]
        })
        .map(|(level, _)| level)
        .last()
        .unwrap_or(0)
}

pub fn depth_scale_from_slider(position: f32) -> f32 {
    10_f32.powf(position.clamp(0.05_f32.log10(), 2.0))
}

pub fn slider_from_depth_scale(scale: f32) -> f32 {
    scale.max(1e-6).log10().clamp(0.05_f32.log10(), 2.0)
}

/// A readable 1/2/5 scale-bar length near 100 screen pixels.
pub fn scale_bar_spec(
    pixels_per_voxel: f64,
    physical_per_voxel: f64,
    unit: Option<&str>,
) -> Option<(f64, String)> {
    if !pixels_per_voxel.is_finite()
        || pixels_per_voxel <= 0.0
        || !physical_per_voxel.is_finite()
        || physical_per_voxel <= 0.0
    {
        return None;
    }
    let target = 100.0 / pixels_per_voxel * physical_per_voxel;
    let power = 10_f64.powf(target.log10().floor());
    let normalized = target / power;
    let step = if normalized >= 5.0 {
        5.0
    } else if normalized >= 2.0 {
        2.0
    } else {
        1.0
    };
    let distance = step * power;
    let width = distance / physical_per_voxel * pixels_per_voxel;
    let normalized_unit = unit.unwrap_or("px").to_ascii_lowercase();
    let unit = match normalized_unit.as_str() {
        "micrometer" | "micrometre" | "um" | "µm" => "µm".to_owned(),
        "millimeter" | "millimetre" | "mm" => "mm".to_owned(),
        "nanometer" | "nanometre" | "nm" => "nm".to_owned(),
        other => other.to_owned(),
    };
    let value = if distance >= 100.0 {
        format!("{distance:.0}")
    } else if distance >= 10.0 {
        format!("{distance:.1}")
    } else {
        format!("{distance:.2}")
    };
    Some((width, format!("{value} {unit}")))
}

/// How far outside the reference layer the 3D orbit target may go, in multiples of its extent
/// (the renderer accepts the same bound). Placed layers can lie well outside it.
pub const MAX_NORMALIZED_FOCUS: f64 = 1000.0;

/// The 2D panes keep a continuous voxel-space focus; the 3D camera expects the same point as
/// a fraction of the reference layer's physical extent. Not clamped to the reference layer (0..1):
/// the target may sit on any placed layer of the scene.
pub fn normalized_focus_xyz(focus: [f64; 3], shape: [u32; 3]) -> [f32; 3] {
    std::array::from_fn(|axis| {
        let value = focus[axis] / f64::from(shape[axis].max(1));
        if value.is_finite() {
            value.clamp(-MAX_NORMALIZED_FOCUS, MAX_NORMALIZED_FOCUS) as f32
        } else {
            0.5
        }
    })
}

/// Compose a pointer drag in the current camera's screen plane. XYZW unit quaternions keep
/// eye and up together, including through a vertical half-turn where a yaw/pitch camera locks.
pub fn drag_orientation(orientation: [f32; 4], dx: i32, dy: i32) -> [f32; 4] {
    let length = (dx as f32).hypot(dy as f32);
    if length == 0.0 {
        return orientation;
    }
    let half = length * 0.005;
    let sine = half.sin() / length;
    let delta = [-dy as f32 * sine, -dx as f32 * sine, 0.0, half.cos()];
    let [ax, ay, az, aw] = orientation;
    let [bx, by, bz, bw] = delta;
    let next = [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ];
    let reciprocal = 1.0
        / next
            .iter()
            .map(|component| component * component)
            .sum::<f32>()
            .sqrt();
    next.map(|component| component * reciprocal)
}

/// Translate browser-down pointer motion into the vertical component expected by the quaternion
/// orbit composer. Direct manipulation is the product default; inversion restores the previous
/// camera-orbit convention. Keeping the policy outside event plumbing makes the default testable.
pub fn vertical_orbit_drag(dy: i32, inverted: bool) -> i32 {
    if inverted {
        dy
    } else {
        dy.saturating_neg()
    }
}

/// Roll the camera by `delta_radians` around its own optical axis. Post-multiplication applies
/// the Z rotation in camera-local coordinates, matching the local screen axes used by pointer
/// orbiting.
pub fn roll_orientation(orientation: [f32; 4], delta_radians: f32) -> [f32; 4] {
    if !delta_radians.is_finite() || delta_radians == 0.0 {
        return orientation;
    }
    let half = delta_radians * 0.5;
    let [ax, ay, az, aw] = orientation;
    let (sine, cosine) = half.sin_cos();
    let next = [
        ax * cosine + ay * sine,
        -ax * sine + ay * cosine,
        aw * sine + az * cosine,
        aw * cosine - az * sine,
    ];
    let norm = next
        .iter()
        .map(|component| component * component)
        .sum::<f32>()
        .sqrt();
    if norm > f32::EPSILON {
        next.map(|component| component / norm)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}
