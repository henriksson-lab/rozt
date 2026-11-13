//! Visible-isosurface painting. Scientific depth and rays come from the same renderer as picks.
//! Depth is adaptively oversampled to target-voxel spacing; unsafe/coarse cases are refused.
use crate::{
    dataset::{
        annotations::{binding::scene_layer_transform, service::render_surface_target},
        imaging::apply_tile_recipe,
    },
    features::{store::FeatureStore, FeatureMutationError as Error},
    render::validation::validate_render_extent,
};
use blockflow_label_edit::{rasterize_brush, BrushStroke};
use newvolim_portable::{
    render::{model::NativePortableDrawRequest, overlays::session_marker_camera},
    session::LocalSession,
};
use newvolim_protocol::{LabelPaintResponse, LabelSurfacePaintRequest, RenderView};
use newvolim_render::{overlay::ProjectionCamera, PickRay};
use newvolim_scene::{LayerId, LayerTransform};
use palace_frame::{CameraControls, FrameSize};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
};
const MAX_DEPTH_PIXELS: u64 = newvolim_protocol::MAX_VOLUME_FRAME_PIXELS;
const MAX_CANDIDATES: usize = 8_000_000;
const MAX_VOXELS: usize = 500_000;

pub(super) fn paint(
    features: &FeatureStore,
    mut session: LocalSession,
    root: &Path,
    label: &str,
    request: LabelSurfacePaintRequest,
) -> Result<LabelPaintResponse, Error> {
    validate(&request)?;
    let store = features.segment_maps();
    let shape =
        store.surface_label_shape(root, label, request.expected_revision, request.timepoint)?;
    apply_tile_recipe(&mut session, request.recipe.as_ref())?;
    session
        .set_timepoint(request.timepoint)
        .map_err(|e| e.to_string())?;
    session
        .set_depth_scale(request.depth_scale)
        .map_err(|e| e.to_string())?;
    let owner = session
        .layer_channels()
        .into_iter()
        .find(|l| l.layer_id == 0 && l.visible)
        .ok_or("reference image is not visible")?;
    let image_shape = session
        .layer_storage(LayerId(0))
        .map_err(|e| e.to_string())?
        .0
        .first()
        .ok_or("image has no level zero")?
        .shape_xyz;
    if image_shape != shape.map(u64::from) {
        return Err(
            "label and reference image grids differ; create an aligned surface annotation layer"
                .into(),
        );
    }
    store.validate_surface_grid(root, label, Path::new(&owner.source_path))?;
    let transform = scene_layer_transform(owner.transform);
    let controls = CameraControls {
        orbit_delta: [0, 0],
        zoom: request.view.zoom,
        orientation: Some(request.view.orientation),
        focus_xyz: request.view.focus_xyz,
    }
    .validate()
    .map_err(|e| e.to_string())?;
    let camera = session_marker_camera(&session, controls)?;
    let calibration = session
        .portable_level_transform(0)
        .map_err(|e| e.to_string())?;
    let scale = depth_supersampling(
        camera,
        calibration,
        transform,
        shape,
        [request.view.width, request.view.height],
    )?;
    let width = request
        .view
        .width
        .checked_mul(scale)
        .ok_or("surface depth width overflow")?;
    let height = request
        .view
        .height
        .checked_mul(scale)
        .ok_or("surface depth height overflow")?;
    if u64::from(width) * u64::from(height) > MAX_DEPTH_PIXELS {
        return Err(
            "Zoom in before painting: surface depth would exceed the 16M-pixel budget".into(),
        );
    }
    validate_render_extent(width, height, RenderView::Volume)?;
    let size = FrameSize::new(width, height).map_err(|e| e.to_string())?;
    let draw = NativePortableDrawRequest {
        orientation: controls.orientation,
        focus_xyz: controls.focus_xyz,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: size.width,
        height: size.height,
        orbit_x: 0,
        orbit_y: 0,
        zoom: controls.zoom,
    };
    let n = (u64::from(width) * u64::from(height)) as usize;
    let mut depth = vec![f32::INFINITY; n];
    let mut rays = vec![None; n];
    let mut owners = vec![u64::MAX; n];
    for target in &request.view.targets {
        let layer = session
            .layer_channels()
            .into_iter()
            .find(|l| l.layer_id == target.layer_id && l.visible)
            .ok_or("surface target is not visible")?;
        if !layer
            .channels
            .iter()
            .any(|c| c.source_index == target.channel && c.enabled)
        {
            return Err("surface target channel is not enabled".into());
        }
        let frame = render_surface_target(&session, *target, draw)?;
        if frame.attachments.first_opacity_distance.len() != n || frame.rays.len() != n {
            return Err("renderer returned an incomplete surface depth frame".into());
        }
        for i in 0..n {
            let d = frame.attachments.first_opacity_distance[i];
            if d.is_finite() && d >= 0. && d < depth[i] {
                depth[i] = d;
                rays[i] = Some(frame.rays[i]);
                owners[i] = target.layer_id;
            }
        }
    }
    let path = request
        .points
        .iter()
        .map(|p| p.map(|v| v * f64::from(scale)))
        .collect::<Vec<_>>();
    let covered = rasterize_brush(
        [width, height],
        &BrushStroke {
            points: path,
            diameter: request.diameter_pixels * f64::from(scale),
        },
    );
    if covered.len() > 250_000 {
        return Err("surface brush exceeds coverage budget; use a smaller brush".into());
    }
    let mut stencil = vec![false; n];
    for p in &covered {
        stencil[p[1] as usize * width as usize + p[0] as usize] = true;
    }
    let sample_pixel = request.points[0].map(|v| (v * f64::from(scale)).floor() as u32);
    let si = sample_pixel[1] as usize * width as usize + sample_pixel[0] as usize;
    if owners[si] != 0 || !depth[si].is_finite() {
        return Err("stroke must start on the visible reference-image isosurface".into());
    }
    let sample_world = hit(rays[si].ok_or("missing sample ray")?, depth[si]);
    let sample = voxel_index(transform.world_to_voxel(sample_world), shape)
        .ok_or("surface sample is outside label")?;
    let voxels = visible_voxels(
        shape,
        transform,
        calibration,
        camera,
        [width, height],
        &depth,
        &rays,
        &owners,
        &stencil,
        &covered,
    )?;
    store.paint_surface_voxels(root, label, request, voxels, sample)
}
fn validate(r: &LabelSurfacePaintRequest) -> Result<(), Error> {
    if r.recipe.as_ref().is_none_or(|recipe| {
        !recipe.layers.iter().any(|layer| {
            layer.layer_id == 0
                && layer
                    .source_revision
                    .as_ref()
                    .is_some_and(|revision| !revision.is_empty())
        })
    }) {
        return Err("surface painting requires a pinned reference-image display recipe".into());
    }
    if r.points.is_empty()
        || r.points.len() > 4096
        || !r.diameter_pixels.is_finite()
        || !(1.0..=512.0).contains(&r.diameter_pixels)
        || r.points.iter().flatten().any(|v| !v.is_finite())
    {
        return Err("surface stroke requires finite points and diameter1..512px".into());
    }
    if r.view.width == 0
        || r.view.height == 0
        || r.view.pixel[0] >= r.view.width
        || r.view.pixel[1] >= r.view.height
    {
        return Err("invalid surface view or sample pixel".into());
    }
    let first = r.points[0].map(|v| v.floor().max(0.) as u32);
    if first != r.view.pixel {
        return Err("surface sample must match the first brush point".into());
    }
    if r.points.iter().any(|p| {
        p[0] < 0.
            || p[1] < 0.
            || p[0] >= f64::from(r.view.width)
            || p[1] >= f64::from(r.view.height)
    }) {
        return Err("surface stroke point is outside the view".into());
    }
    let mut targets = BTreeSet::new();
    if r.view.targets.is_empty()
        || r.view.targets.len() > 4
        || r.view
            .targets
            .iter()
            .any(|t| !t.isosurface_value.is_finite() || !targets.insert((t.layer_id, t.channel)))
    {
        return Err("surface view needs1..4 unique finite isosurface targets".into());
    }
    if !r.view.targets.iter().any(|t| t.layer_id == 0) {
        return Err("no reference-image isosurface is enabled".into());
    }
    Ok(())
}
fn depth_supersampling(
    camera: ProjectionCamera,
    calibration: LayerTransform,
    transform: LayerTransform,
    shape: [u32; 3],
    size: [u32; 2],
) -> Result<u32, Error> {
    let mut far = 0f32;
    for corner in 0..8 {
        let p = transform.voxel_to_world(std::array::from_fn(|d| {
            if corner & (1 << d) == 0 {
                0.
            } else {
                f64::from(shape[d].saturating_sub(1))
            }
        }));
        if let Some(projected) = project_world(camera, calibration, p, size) {
            far = far.max(projected.forward_distance);
        }
    }
    let minimum = transform
        .scale
        .into_iter()
        .map(f64::abs)
        .fold(f64::INFINITY, f64::min);
    let world_per_pixel = 1. / f64::from(camera.pixels_per_unit(far, size[1]));
    let scale = (world_per_pixel / minimum).ceil().max(1.);
    let viewport_pixels = u64::from(size[0]) * u64::from(size[1]);
    let maximum_scale = ((MAX_DEPTH_PIXELS as f64 / viewport_pixels.max(1) as f64).sqrt()).floor();
    if !scale.is_finite() || scale > maximum_scale || scale > u32::MAX as f64 {
        return Err(format!(
            "Zoom in before painting: {scale:.0}x depth sampling for {}x{} pixels exceeds the 16M-pixel budget (maximum {maximum_scale:.0}x)",
            size[0], size[1],
        ).into());
    }
    Ok(scale as u32)
}
fn hit(ray: PickRay, depth: f32) -> [f64; 3] {
    std::array::from_fn(|d| ray.origin[d] + ray.direction[d] * f64::from(depth))
}
fn voxel_index(q: [f64; 3], shape: [u32; 3]) -> Option<[u32; 3]> {
    let v = q.map(|x| x.round());
    (v.iter()
        .enumerate()
        .all(|(d, x)| x.is_finite() && *x >= 0. && *x < f64::from(shape[d])))
    .then(|| v.map(|x| x as u32))
}
#[allow(clippy::too_many_arguments)]
fn visible_voxels(
    shape: [u32; 3],
    transform: LayerTransform,
    calibration: LayerTransform,
    camera: ProjectionCamera,
    size: [u32; 2],
    depth: &[f32],
    rays: &[Option<PickRay>],
    owners: &[u64],
    stencil: &[bool],
    covered: &[[u32; 2]],
) -> Result<Vec<[u32; 3]>, Error> {
    let mut points = BTreeSet::new();
    let mut checked = 0usize;
    let mut visited = HashSet::new();
    let origin_local = [
        f64::from(camera.origin[2]),
        f64::from(camera.origin[1]),
        f64::from(camera.origin[0]),
    ];
    let origin_world = calibration.voxel_to_world(std::array::from_fn(|d| {
        origin_local[d] / calibration.scale[d].abs()
    }));
    for p in covered {
        let i = p[1] as usize * size[0] as usize + p[0] as usize;
        if owners[i] != 0 || !depth[i].is_finite() {
            continue;
        }
        let Some(ray) = rays[i] else {
            continue;
        };
        let q = transform.world_to_voxel(hit(ray, depth[i]));
        let low = q.map(|x| (x - 1.5).floor().max(0.) as u32);
        let high = std::array::from_fn::<_, 3, _>(|d| {
            ((q[d] + 1.5).ceil().max(0.) as u32).min(shape[d].saturating_sub(1))
        });
        for z in low[2]..=high[2] {
            for y in low[1]..=high[1] {
                for x in low[0]..=high[0] {
                    let v = [x, y, z];
                    // Each centre has a fixed projected pixel and depth test. Oversampled
                    // neighbors must not repeat that work or consume the candidate budget.
                    if !visited.insert(v) {
                        continue;
                    }
                    checked += 1;
                    if checked > MAX_CANDIDATES {
                        return Err(
                            "surface stroke exceeds voxel-search budget; use a smaller brush"
                                .into(),
                        );
                    }
                    let world = transform.voxel_to_world(v.map(f64::from));
                    let Some(proj) = project_world(camera, calibration, world, size) else {
                        continue;
                    };
                    let pixel = proj.pixel.map(|f| (f + 0.5).floor());
                    if pixel[0] < 0.
                        || pixel[1] < 0.
                        || pixel[0] >= size[0] as f32
                        || pixel[1] >= size[1] as f32
                    {
                        continue;
                    }
                    let j = pixel[1] as usize * size[0] as usize + pixel[0] as usize;
                    let direction = std::array::from_fn(|d| {
                        (world[d] - origin_world[d]) / f64::from(proj.ray_distance)
                    });
                    let local = transform.world_direction_to_voxel(direction);
                    // A ray through the voxel centre exits at the first of its six faces.
                    let inverse = local.into_iter().map(f64::abs).fold(0., f64::max);
                    let tolerance =
                        0.5 / inverse + 8. * f64::from(f32::EPSILON) * f64::from(proj.ray_distance);
                    if stencil[j]
                        && owners[j] == 0
                        && depth[j].is_finite()
                        && (f64::from(proj.ray_distance) - f64::from(depth[j])).abs() <= tolerance
                    {
                        points.insert(v);
                        if points.len() > MAX_VOXELS {
                            return Err(
                                "surface stroke exceeds voxel budget; use a smaller brush".into()
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(points.into_iter().collect())
}

/// Same reference-voxel/physical-ZYX conversion as the portable annotation projector.
fn project_world(
    camera: ProjectionCamera,
    calibration: LayerTransform,
    world: [f64; 3],
    size: [u32; 2],
) -> Option<newvolim_render::overlay::MarkerProjection> {
    let q = calibration.world_to_voxel(world);
    camera.project(
        [
            (q[2] * calibration.scale[2].abs()) as f32,
            (q[1] * calibration.scale[1].abs()) as f32,
            (q[0] * calibration.scale[0].abs()) as f32,
        ],
        size[0],
        size[1],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Exercises the actual GPU route rather than synthetic geometry arrays. Display frames
    /// deliberately omit CPU rays; surface picking must explicitly request their materialization.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn rendered_surface_depth_and_rays_cover_the_requested_extent() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("0")).unwrap();
        std::fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        std::fs::write(root.join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[3,2,4]},{"type":"translation","translation":[7,-9,11]}]}]}]}"#).unwrap();
        std::fs::write(root.join("0/.zarray"), r#"{"zarr_format":2,"shape":[16,16,16],"chunks":[16,16,16],"dtype":"|u1","compressor":null,"fill_value":0,"order":"C","filters":null}"#).unwrap();
        let mut values = vec![0u8; 16 * 16 * 16];
        for z in 0i32..16 {
            for y in 0i32..16 {
                for x in 0i32..16 {
                    if (x - 8).pow(2) + (y - 8).pow(2) + (z - 8).pow(2) <= 25 {
                        values[(z * 256 + y * 16 + x) as usize] = 255;
                    }
                }
            }
        }
        std::fs::write(root.join("0/0.0.0"), values).unwrap();
        let session = crate::session_store::SessionStore::default()
            .session_for("surface-paint-ray-test", root)
            .unwrap();
        let draw = NativePortableDrawRequest {
            orientation: None,
            focus_xyz: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            // Cross the former 65535x64 one-dimensional GPU dispatch ceiling.
            width: 2049,
            height: 2048,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let target = newvolim_protocol::LandmarkSurfaceTarget {
            layer_id: 0,
            channel: 0,
            isosurface_value: 128.0,
        };
        let frame = render_surface_target(&session, target, draw).unwrap();
        let pixels = draw.width as usize * draw.height as usize;
        assert!(pixels > 65535 * 64);
        assert_eq!(frame.attachments.first_opacity_distance.len(), pixels);
        assert_eq!(frame.rays.len(), pixels);
        // Both flattened dispatch rows must write genuine hits. A missing second row
        // can leave zero-initialized depth buffers that still pass a finiteness check.
        for y in [draw.height / 2 - 100, draw.height / 2 + 100] {
            let index = y as usize * draw.width as usize + draw.width as usize / 2;
            let distance = frame.attachments.first_opacity_distance[index];
            assert!(
                distance.is_finite() && distance > 0.0,
                "missing hit at row {y}"
            );
            let point = session
                .portable_level_transform(0)
                .unwrap()
                .world_to_voxel(hit(frame.rays[index], distance));
            assert!(
                point.iter().all(|q| (-0.5..15.5).contains(q)),
                "hit outside source at row {y}: {point:?}"
            );
        }
        assert!(frame
            .attachments
            .first_opacity_distance
            .iter()
            .any(|d| d.is_finite()));
        let mut display = session.clone();
        display
            .retain_isosurface_target(LayerId(0), 0, 128.0)
            .unwrap();
        let (_, display_frame) = newvolim_portable::render::payload::planned_scene_route_frame(
            &display,
            draw,
            &newvolim_render::overlay::MarkerSet::default(),
            true,
            false,
        )
        .unwrap();
        assert!(
            display_frame.rays.is_empty(),
            "display must retain lazy GPU ray generation"
        );
        assert_eq!(
            frame.attachments.first_opacity_distance,
            display_frame.attachments.first_opacity_distance
        );
    }
    fn scene() -> (
        ProjectionCamera,
        LayerTransform,
        Vec<f32>,
        Vec<Option<PickRay>>,
    ) {
        let camera = ProjectionCamera {
            origin: [0., 0., -10.],
            forward: [0., 0., 1.],
            right: [0., 1., 0.],
            up: [1., 0., 0.],
            focal_scale: 0.3,
        };
        let calibration = LayerTransform::new([1., 1., 1.], [100., 200., 300.]).unwrap();
        let mut depth = Vec::new();
        let mut rays = Vec::new();
        for y in 0..21 {
            for x in 0..21 {
                let h = (2. * (x as f64 + 0.5) / 21. - 1.) * 0.3;
                let v = (1. - 2. * (y as f64 + 0.5) / 21.) * 0.3;
                let n = (1. + h * h + v * v).sqrt();
                let direction = [1. / n, h / n, v / n];
                let origin = calibration.voxel_to_world([-10., 0., 0.]);
                depth.push((10. / direction[0]) as f32);
                rays.push(Some(PickRay { origin, direction }));
            }
        }
        (camera, calibration, depth, rays)
    }
    #[test]
    fn front_surface_fills_visible_grid_but_never_back_wall_or_other_image() {
        let (camera, calibration, depth, rays) = scene();
        let transform = LayerTransform::new([1., 1., 1.], [100., 198., 298.]).unwrap();
        let covered = (0..21)
            .flat_map(|y| (0..21).map(move |x| [x, y]))
            .collect::<Vec<_>>();
        let mask = vec![true; 441];
        let owners = vec![0; 441];
        let vox = visible_voxels(
            [3, 5, 5],
            transform,
            calibration,
            camera,
            [21, 21],
            &depth,
            &rays,
            &owners,
            &mask,
            &covered,
        )
        .unwrap();
        assert_eq!(vox.len(), 25, "whole flat surface, no zoom-out point holes");
        assert!(
            vox.iter().all(|p| p[0] == 0),
            "behind surface must remain untouched"
        );
        let owners = (0..441)
            .map(|i| if i % 21 >= 10 { 1 } else { 0 })
            .collect::<Vec<_>>();
        let limited = visible_voxels(
            [3, 5, 5],
            transform,
            calibration,
            camera,
            [21, 21],
            &depth,
            &rays,
            &owners,
            &mask,
            &covered,
        )
        .unwrap();
        assert!(!limited.is_empty());
        assert!(
            limited.iter().all(|p| p[1] < 2),
            "another image's front surface occludes reference voxels"
        );
    }
    #[test]
    fn nonzero_calibration_and_anisotropic_posed_voxels_round_trip() {
        let (camera, calibration, _, _) = scene();
        let pose = newvolim_scene::RigidPlacement::new(
            [
                0.,
                0.,
                std::f64::consts::FRAC_1_SQRT_2,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            [7., -3., 11.],
        )
        .unwrap();
        let target = LayerTransform::new([0.5, 2., 3.], [2., 4., 6.])
            .unwrap()
            .with_placement(pose)
            .unwrap();
        let q = [3., 5., 7.];
        let world = target.voxel_to_world(q);
        let back = target.world_to_voxel(world);
        for d in 0..3 {
            assert!((back[d] - q[d]).abs() < 1e-12);
        }
        let centre = calibration.voxel_to_world([0., 0., 0.]);
        let p = project_world(camera, calibration, centre, [21, 21]).unwrap();
        assert!((p.pixel[0] - 10.).abs() < 1e-5 && (p.pixel[1] - 10.).abs() < 1e-5);
        assert!((p.ray_distance - 10.).abs() < 1e-5);
        assert!(depth_supersampling(camera, calibration, calibration, [3, 5, 5], [21, 21]).is_ok());
        assert!(
            depth_supersampling(
                camera,
                calibration,
                LayerTransform::new([0.001; 3], [100., 200., 300.]).unwrap(),
                [3; 3],
                [21, 21]
            )
            .is_err(),
            "unsafe depth sampling must refuse before edits"
        );
    }
    #[test]
    fn depth_sampling_is_bounded_by_actual_viewport_memory() {
        let (camera, calibration, _, _) = scene();
        for (spacing, expected) in [(1.3, 5), (1.1, 6), (0.8, 8)] {
            let transform = LayerTransform::new([spacing; 3], calibration.translation).unwrap();
            assert_eq!(
                depth_supersampling(camera, calibration, transform, [1; 3], [1, 1]).unwrap(),
                expected
            );
        }
        let fine = LayerTransform::new([0.001; 3], calibration.translation).unwrap();
        assert!(depth_supersampling(camera, calibration, fine, [1; 3], [1, 1]).is_err());
        let normal_view = [499, 339];
        // The same fine target is admitted for small views, but refused before allocation
        // when the full requested depth frame would exceed the shared renderer budget.
        assert!(depth_supersampling(camera, calibration, calibration, [1; 3], normal_view).is_ok());
    }
    #[test]
    fn turnover_pose_paints_the_correct_source_side_with_anisotropic_voxels() {
        let (camera, calibration, depth, rays) = scene();
        let pose = newvolim_scene::RigidPlacement::new([1., 0., 0., 0.], [0., 400., 600.]).unwrap();
        let transform = LayerTransform::new([0.5, 1., 1.2], [100., 198., 297.6])
            .unwrap()
            .with_placement(pose)
            .unwrap();
        let covered = (0..21)
            .flat_map(|y| (0..21).map(move |x| [x, y]))
            .collect::<Vec<_>>();
        let stencil = (0..441).map(|i| i % 21 < 10).collect::<Vec<_>>();
        let vox = visible_voxels(
            [3, 5, 5],
            transform,
            calibration,
            camera,
            [21, 21],
            &depth,
            &rays,
            &vec![0; 441],
            &stencil,
            &covered,
        )
        .unwrap();
        assert_eq!(vox.len(), 10);
        assert!(
            vox.iter().all(|p| p[0] == 0 && p[1] >= 3),
            "turnover reverses source Y/Z, preserving the front depth and source indices"
        );
    }
}
