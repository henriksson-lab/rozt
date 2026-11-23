use super::model::NativePortableDrawRequest;
use crate::session::LocalSession;
use palace_frame::{CameraControls, FrameSize};
use std::path::Path;

pub(crate) fn fixed_reference_geometry(
    session: &LocalSession,
) -> Result<(newvolim_scene::LayerTransform, [u32; 3]), String> {
    let dimensions = session
        .summary()
        .voxel_shape_xyz
        .ok_or("reference dataset has no spatial shape")?;
    let dimensions = dimensions
        .map(u32::try_from)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "reference dimensions exceed renderer range")?;
    let transform = session
        .portable_level_transform(0)
        .map_err(|error| error.to_string())?;
    Ok((transform, [dimensions[0], dimensions[1], dimensions[2]]))
}

/// One unclipped physical ray with the same fixed reference geometry as scene rendering.
/// Context picking never allocates a frame-sized ray table or renders an image.
pub fn portable_scene_world_ray(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
    pixel: [u32; 2],
) -> Result<newvolim_render::PickRay, String> {
    let (transform, shape) = fixed_reference_geometry(session)?;
    let ray = demand_world_ray(
        [shape[2], shape[1], shape[0]],
        [
            transform.scale[2] as f32,
            transform.scale[1] as f32,
            transform.scale[0] as f32,
        ],
        transform,
        size,
        controls,
        pixel,
    )?;
    newvolim_render::PickRay::new(ray.origin().map(f64::from), ray.direction().map(f64::from))
        .map_err(|e| e.to_string())
}

pub(crate) fn fitted_session_basis(
    session: &LocalSession,
    controls: CameraControls,
) -> Result<(palace_frame::CameraRayBasis, [f32; 3]), String> {
    let shape = session
        .summary()
        .voxel_shape_xyz
        .ok_or("annotation projection needs level-zero XYZ shape")?;
    let dimensions_zyx = [shape[2], shape[1], shape[0]]
        .map(|value| u32::try_from(value).map_err(|_| "annotation volume dimension exceeds u32"))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("annotation projection needs level-zero spacing")?;
    let basis = palace_frame::camera_ray_basis_for_geometry(
        [dimensions_zyx[0], dimensions_zyx[1], dimensions_zyx[2]],
        [spacing[2], spacing[1], spacing[0]],
        controls,
    )
    .map_err(|error| error.to_string())?;
    Ok((basis, spacing))
}
pub(super) fn portable_world_camera(
    session: &LocalSession,
    request: NativePortableDrawRequest,
) -> Result<palace_core::gpu::world_annotation::WorldAnnotationCamera, String> {
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|e| e.to_string())?;
    let (basis, spacing) = fitted_session_basis(session, controls)?;
    let calibration = session
        .portable_level_transform(0)
        .map_err(|e| e.to_string())?;
    let origin = calibration.world_to_voxel([0.; 3]);
    let radius_axes_zyx = std::array::from_fn(|k| {
        let mut axis = [0.; 3];
        axis[k] = 1.;
        let point = calibration.world_to_voxel(axis);
        std::array::from_fn(|j| (point[2 - j] - origin[2 - j]) as f32 * spacing[2 - j])
    });
    let camera = palace_core::gpu::world_annotation::WorldAnnotationCamera {
        origin_zyx: basis.origin,
        forward_zyx: basis.forward,
        right_zyx: basis.right,
        up_zyx: basis.up,
        focal_scale: basis.focal_scale,
        radius_axes_zyx,
    };
    camera.validate()?;
    Ok(camera)
}
pub fn portable_demand_world_rays(
    dimensions_xyz: [u32; 3],
    size: FrameSize,
    controls: CameraControls,
    transform: newvolim_scene::LayerTransform,
    minimum: [f32; 3],
    maximum: [f32; 3],
) -> Result<Vec<palace_core::gpu::PortableRayInterval>, String> {
    // Derive the camera from the admitted layer's own geometry rather than by re-opening the
    // dataset. Palace's file-opening camera helper is three-dimensional, so a source with a
    // channel axis cannot be opened through it at all; the camera only needs ZYX dimensions and
    // spacing, and `camera_ray_for_geometry` is proven to fit the identical camera.
    //
    // The physical box is level-invariant, so an admitted coarser level's dimensions paired with
    // that level's spacing fit the same camera as level zero.
    let dimensions_zyx = [dimensions_xyz[2], dimensions_xyz[1], dimensions_xyz[0]];
    let spacing_zyx = [
        transform.scale[2].abs() as f32,
        transform.scale[1].abs() as f32,
        transform.scale[0].abs() as f32,
    ];
    let count = (size.width as usize)
        .checked_mul(size.height as usize)
        .ok_or_else(|| "demand-driven ray count overflows usize".to_owned())?;
    // Fit once and expand directly into clipped world rays. Independent scanline groups can
    // run on native worker threads; each group keeps pixel order, preserving the exact ray
    // words used by the browser plan and the single-pixel path.
    let basis = palace_frame::camera_ray_basis_for_geometry(dimensions_zyx, spacing_zyx, controls)
        .map_err(|error| error.to_string())?;
    #[cfg(not(target_arch = "wasm32"))]
    if count >= 65_536 {
        let workers = std::thread::available_parallelism()
            .map(|count| count.get().min(8))
            .unwrap_or(1);
        if workers > 1 {
            let rows_per_worker = (size.height as usize).div_ceil(workers);
            return std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for start in (0..size.height).step_by(rows_per_worker) {
                    let end = start
                        .saturating_add(rows_per_worker as u32)
                        .min(size.height);
                    handles.push(scope.spawn(move || {
                        demand_world_ray_rows(basis, size, transform, minimum, maximum, start, end)
                    }));
                }
                let mut rays = Vec::with_capacity(count);
                for handle in handles {
                    rays.extend(
                        handle
                            .join()
                            .map_err(|_| "demand ray worker panicked".to_owned())??,
                    );
                }
                Ok(rays)
            });
        }
    }
    demand_world_ray_rows(basis, size, transform, minimum, maximum, 0, size.height)
}

/// Exact strided subset of the full frame's rays. Pixel centres and camera aspect use
/// the original extent; rendering a smaller camera would produce different rays.
pub(crate) fn portable_demand_world_rays_strided(
    dimensions_xyz: [u32; 3],
    size: FrameSize,
    controls: CameraControls,
    transform: newvolim_scene::LayerTransform,
    minimum: [f32; 3],
    maximum: [f32; 3],
    stride: u32,
) -> Result<Vec<palace_core::gpu::PortableRayInterval>, String> {
    if stride == 0 {
        return Err("ray sampling stride must be nonzero".into());
    }
    let basis = palace_frame::camera_ray_basis_for_geometry(
        [dimensions_xyz[2], dimensions_xyz[1], dimensions_xyz[0]],
        [
            transform.scale[2].abs() as f32,
            transform.scale[1].abs() as f32,
            transform.scale[0].abs() as f32,
        ],
        controls,
    )
    .map_err(|error| error.to_string())?;
    // Keep the established dense ray generator unchanged. Generate only sampled scanlines
    // and retain their exact strided pixels; this also preserves its floating-point path.
    let mut rays = Vec::with_capacity(
        size.width.div_ceil(stride) as usize * size.height.div_ceil(stride) as usize,
    );
    for y in (0..size.height).step_by(stride as usize) {
        let row = demand_world_ray_rows(basis, size, transform, minimum, maximum, y, y + 1)?;
        rays.extend(row.into_iter().step_by(stride as usize));
    }
    Ok(rays)
}

fn demand_world_ray_rows(
    basis: palace_frame::CameraRayBasis,
    size: FrameSize,
    transform: newvolim_scene::LayerTransform,
    minimum: [f32; 3],
    maximum: [f32; 3],
    start: u32,
    end: u32,
) -> Result<Vec<palace_core::gpu::PortableRayInterval>, String> {
    use palace_core::{data::Vector, dim::D3};
    let forward: Vector<D3, f32> = basis.forward.into();
    let right: Vector<D3, f32> = basis.right.into();
    let up: Vector<D3, f32> = basis.up.into();
    let aspect = size.width as f32 / size.height as f32;
    let mut rays = Vec::with_capacity((end - start) as usize * size.width as usize);
    for y in start..end {
        let vertical = 1.0 - (2.0 * (y as f32 + 0.5) / size.height as f32);
        for x in 0..size.width {
            let horizontal = (2.0 * (x as f32 + 0.5) / size.width as f32) - 1.0;
            let direction = (forward
                + right.scale(horizontal * aspect * basis.focal_scale)
                + up.scale(vertical * basis.focal_scale))
            .normalized();
            let ray = palace_frame::CameraRay {
                origin: basis.origin,
                direction: [direction[0], direction[1], direction[2]],
            };
            let ray = demand_world_ray_from_camera(ray, transform)?;
            rays.push(demand_clipped_ray(ray, minimum, maximum)?);
        }
    }
    Ok(rays)
}

/// One physical world ray for a pixel, **unclipped**.
///
/// Shared by the frame's ray table and by level selection so the two cannot disagree about the
/// camera. Palace returns its ray in ZYX voxel coordinates, so the axis swap and the
/// voxel-to-world mapping both belong here rather than being repeated at each call site — getting
/// either wrong silently compares a ray in one space against a box in another.
///
/// Clipping is the caller's step, and deliberately so. Two neighbouring rays clipped to the same
/// box generally have *different* near distances, and `portable_pixel_footprint` measures both
/// rays at one shared distance; handing it independently clipped rays makes the measurement
/// unrepresentable for whichever ray enters later.
pub fn demand_world_ray(
    dimensions_zyx: [u32; 3],
    spacing_zyx: [f32; 3],
    transform: newvolim_scene::LayerTransform,
    size: FrameSize,
    controls: CameraControls,
    pixel: [u32; 2],
) -> Result<palace_core::gpu::PortableRayInterval, String> {
    let ray =
        palace_frame::camera_ray_for_geometry(dimensions_zyx, spacing_zyx, size, controls, pixel)
            .map_err(|error| error.to_string())?;
    demand_world_ray_from_camera(ray, transform)
}

/// The ZYX-voxel to XYZ-physical conversion, shared by the single-ray and whole-frame paths.
/// A fitted Palace camera ray as a physical world ray of the admitted layer.
///
/// Palace fits its camera in **physical** units: `CameraState::for_volume` places the eye 1.5
/// diagonals from the centre of `spacing × dimensions`, and the ray's direction is a unit vector
/// in that frame. The frame has voxel `i` centred at `i × spacing` and no translation, which is
/// exactly NGFF's `translation + i × scale` minus its translation — so the world ray is the
/// Palace ray plus the layer translation, and the scale must **not** be applied again. It was,
/// until the first real Palace depth surface exposed it: on the anisotropic fixture the eye was
/// scaled 0.26× into a corner of the box and every ray hit.
pub fn demand_world_ray_from_camera(
    ray: palace_frame::CameraRay,
    transform: newvolim_scene::LayerTransform,
) -> Result<palace_core::gpu::PortableRayInterval, String> {
    let origin_xyz = [ray.origin[2], ray.origin[1], ray.origin[0]];
    let direction = [ray.direction[2], ray.direction[1], ray.direction[0]];
    let origin = std::array::from_fn(|axis| {
        (f64::from(origin_xyz[axis]) + transform.translation[axis]) as f32
    });
    palace_core::gpu::PortableRayInterval::new(origin, direction, 0.0, f32::MAX)
        .ok_or_else(|| "demand-driven scene ray is invalid".to_owned())
}

/// Restrict a ray to the layer's box, or make it a degenerate transparent interval if it misses.
pub fn demand_clipped_ray(
    ray: palace_core::gpu::PortableRayInterval,
    minimum: [f32; 3],
    maximum: [f32; 3],
) -> Result<palace_core::gpu::PortableRayInterval, String> {
    ray.clipped_to_aabb(minimum, maximum)
        .or_else(|| {
            palace_core::gpu::PortableRayInterval::new(ray.origin(), ray.direction(), 0.0, 0.0)
        })
        .ok_or_else(|| {
            "demand-driven scene ray is not representable as a transparent interval".to_owned()
        })
}

pub fn level_zero_spacing_xyz(session: &LocalSession) -> Result<[f32; 3], String> {
    let transform = session
        .portable_level_transform(0)
        .map_err(|error| error.to_string())?;
    Ok(transform.scale.map(|value| value.abs() as f32))
}

/// Palace's fitted camera is physical (see [`demand_world_ray_from_camera`]); the direct portable
/// volume marches in level-zero voxel coordinates, so the ray is divided by `spacing_xyz` here.
/// Passing the physical ray through unchanged put the camera `spacing` times too close on every
/// dataset whose spacing is not one voxel.
pub fn portable_camera_rays_xyz(
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    volume_origin_xyz: [u64; 3],
    spacing_xyz: [f32; 3],
) -> Result<Vec<newvolim_render::PortableCameraRay>, String> {
    if spacing_xyz
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        return Err("portable camera requires a positive finite level-zero spacing".into());
    }
    let count = usize::try_from(size.width)
        .ok()
        .and_then(|width| width.checked_mul(size.height as usize))
        .ok_or_else(|| "portable camera ray count overflows usize".to_owned())?;
    if count > newvolim_render::NativePortableCameraDrawInput::MAX_RAYS {
        return Err(format!(
            "portable camera requires {count} rays, exceeding the {}-ray bound",
            newvolim_render::NativePortableCameraDrawInput::MAX_RAYS
        ));
    }
    // Open the dataset once for the whole frame. `camera_ray_for_local_zarr` opens it per call,
    // which is right for a single pick and pathological for a ray table: measured in release, a
    // 256x192 frame spent 16.2 s here before this change and 5.2 ms after.
    let rays = palace_frame::camera_rays_for_local_zarr(root, size, controls)
        .map_err(|error| error.to_string())?;
    Ok(rays
        .into_iter()
        .map(|ray| {
            // Palace rays are ZYX and physical. The portable page is the requested XYZ
            // subvolume in voxel units, so reorder, divide by the spacing, and translate only
            // origins into that local space; a direction rescaled per axis is renormalized.
            let raw = [
                ray.direction[2] / spacing_xyz[0],
                ray.direction[1] / spacing_xyz[1],
                ray.direction[0] / spacing_xyz[2],
            ];
            let length = raw.iter().map(|value| value * value).sum::<f32>().sqrt();
            newvolim_render::PortableCameraRay {
                origin_xyz: [
                    ray.origin[2] / spacing_xyz[0] - volume_origin_xyz[0] as f32,
                    ray.origin[1] / spacing_xyz[1] - volume_origin_xyz[1] as f32,
                    ray.origin[0] / spacing_xyz[2] - volume_origin_xyz[2] as f32,
                ],
                direction_xyz: raw.map(|value| value / length),
            }
        })
        .collect())
}

/// Convert the Palace-derived local voxel rays for the admitted reference layer into normalized
/// physical world rays. The scene renderer then independently inverts every other layer's
/// transform, so camera authority is never copied from an arbitrary layer ordinal.
pub fn portable_scene_world_rays(
    session: &LocalSession,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<Vec<newvolim_render::PortableWorldRay>, String> {
    let (reference_transform, _) = fixed_reference_geometry(session)?;
    let local = portable_camera_rays_xyz(
        root,
        size,
        controls,
        [0; 3],
        reference_transform.scale.map(|value| value.abs() as f32),
    )?;
    local
        .into_iter()
        .map(|ray| {
            let global_origin = std::array::from_fn(|axis| f64::from(ray.origin_xyz[axis]));
            let world_origin = reference_transform.voxel_to_world(global_origin);
            let raw_direction =
                reference_transform.voxel_direction_to_world(ray.direction_xyz.map(f64::from));
            let length = raw_direction
                .iter()
                .map(|component| component * component)
                .sum::<f64>()
                .sqrt();
            let direction = raw_direction.map(|component| component / length);
            newvolim_render::PortableWorldRay::new(world_origin, direction)
                .map_err(|error| error.to_string())
        })
        .collect()
}

#[cfg(test)]
mod strided_tests {
    use super::*;
    #[test]
    fn compact_camera_cpu_reference_matches_the_established_fitted_rays() {
        let dimensions = [41, 65, 33];
        let transform =
            newvolim_scene::LayerTransform::new([1.3, 2.1, 0.7], [100., -25., 42.]).unwrap();
        let (minimum, maximum) =
            super::super::geometry::layer_world_box(transform, [0; 3], dimensions);
        let size = FrameSize::new(65, 51).unwrap();
        for controls in [
            CameraControls::default(),
            CameraControls {
                orientation: Some([0., -0.24740396, 0., 0.9689124]),
                zoom: 0.5,
                focus_xyz: Some([0.3, 0.7, 0.4]),
                ..CameraControls::default()
            },
        ] {
            let basis = palace_frame::camera_ray_basis_for_geometry(
                [33, 65, 41],
                [0.7, 2.1, 1.3],
                controls,
            )
            .unwrap();
            let origin = std::array::from_fn(|axis| {
                (f64::from(basis.origin[2 - axis]) + transform.translation[axis]) as f32
            });
            let camera = palace_core::gpu::PortableDvrCamera::new(
                size.width,
                size.height,
                origin,
                basis.forward,
                basis.right,
                basis.up,
                basis.focal_scale,
                minimum,
                maximum,
            )
            .unwrap();
            let compact = palace_core::gpu::PortableDvrRayTable::from_camera(camera);
            let explicit =
                portable_demand_world_rays(dimensions, size, controls, transform, minimum, maximum)
                    .unwrap();
            assert_eq!(&compact[..], &explicit);
        }
    }

    #[test]
    fn strided_rays_are_exact_full_frame_pixels_including_parallel_and_edge_rows() {
        let dimensions = [41, 65, 33];
        let transform =
            newvolim_scene::LayerTransform::new([1.3, 2.1, 0.7], [100., -25., 42.]).unwrap();
        let (minimum, maximum) =
            super::super::geometry::layer_world_box(transform, [0; 3], dimensions);
        for (width, height) in [(65, 51), (320, 241)] {
            let size = FrameSize::new(width, height).unwrap();
            for controls in [
                CameraControls::default(),
                CameraControls {
                    orientation: Some([0., -0.24740396, 0., 0.9689124]),
                    zoom: 0.5,
                    focus_xyz: Some([0.3, 0.7, 0.4]),
                    ..CameraControls::default()
                },
            ] {
                let full = portable_demand_world_rays(
                    dimensions, size, controls, transform, minimum, maximum,
                )
                .unwrap();
                for stride in [1, 8, 17] {
                    let sparse = portable_demand_world_rays_strided(
                        dimensions, size, controls, transform, minimum, maximum, stride,
                    )
                    .unwrap();
                    let expected: Vec<_> = (0..height)
                        .step_by(stride as usize)
                        .flat_map(|y| {
                            (0..width)
                                .step_by(stride as usize)
                                .map(move |x| (y * width + x) as usize)
                        })
                        .map(|i| full[i].words())
                        .collect();
                    assert_eq!(
                        sparse.iter().map(|r| r.words()).collect::<Vec<_>>(),
                        expected
                    );
                }
                assert!(portable_demand_world_rays_strided(
                    dimensions, size, controls, transform, minimum, maximum, 0
                )
                .is_err());
            }
        }
    }
}
