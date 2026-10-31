use super::{
    chunked_two_level_store, composite_scene_overlays, demand_driven_scene_camera_draw_with_rays,
    demand_scene_plan_only, empty_scene_frame, layer_world_box, palace_transfer_from_channel_state,
    pick_in_route_frame, pick_local_dataset_annotation, portable_orthogonal_slice_pngs_for_view,
    render_demand_driven_scene_camera_draw, render_local_zarr_with_camera_attachments,
    scene_route_frame, session_marker_camera, Annotation, CameraControls, ChannelState,
    ChannelWindow, DepthAttachment, FramePayload, FrameSize, LayerRenderLimits, LocalSession,
    NativePortableDrawRequest, Path, PathBuf, PickableDepthCache, RouteFrame, RouteRenderer,
    STANDARD,
};
use base64::Engine;

/// The convention, stated as an invariant: the position an annotation is stored at for voxel
/// `i` (`voxel_to_world`, NGFF's `translation + i × scale`) is the *centre* of the cell the
/// layer box assigns to voxel `i` — so the sampling rule `floor((p - min) / extent × dims)`
/// reads voxel `i` there, on every axis, at any page origin, under anisotropic scale and
/// translation. A corner-based box puts it on the cell's edge instead.
#[test]
fn layer_world_box_centres_each_voxel_on_its_annotation_position() {
    let transform =
        newvolim_scene::LayerTransform::new([0.26, 0.5, 0.29], [10.0, -3.0, 7.25]).unwrap();
    let origin = [5_u64, 0, 12];
    let dimensions = [8_u32, 3, 4];
    let (minimum, maximum) = layer_world_box(transform, origin, dimensions);
    let corner = transform.voxel_to_world(origin.map(|v| v as f64 - 0.5));
    for axis in 0..3 {
        assert!((f64::from(minimum[axis]) - corner[axis]).abs() < 1e-5);
    }
    for x in 0..u64::from(dimensions[0]) {
        for y in 0..u64::from(dimensions[1]) {
            for z in 0..u64::from(dimensions[2]) {
                let voxel = [origin[0] + x, origin[1] + y, origin[2] + z];
                let placed = transform.voxel_to_world(voxel.map(|v| v as f64));
                for (axis, local) in [x, y, z].into_iter().enumerate() {
                    let cell = (placed[axis] - f64::from(minimum[axis]))
                        / f64::from(maximum[axis] - minimum[axis])
                        * f64::from(dimensions[axis]);
                    assert!(
                        (cell - (local as f64 + 0.5)).abs() < 1e-4,
                        "voxel {voxel:?} axis {axis}: annotation position falls at cell \
                             coordinate {cell}, not the centre of cell {local}"
                    );
                }
            }
        }
    }
}

/// The channel-state transfer is the table the demand route classifies with: below the
/// window nothing, at the window's end full opacity scaled by the channel's opacity, the
/// channel's colour throughout.
#[test]
fn channel_state_transfer_maps_window_and_opacity_to_the_table() {
    let state = ChannelState {
        enabled: true,
        color_srgb: [10, 200, 30],
        window: ChannelWindow::new(1000.0, 3000.0).unwrap(),
        opacity: 0.5,
        inverted: false,
        volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
        isosurface_value: 2000.0,
    };
    let transfer = palace_transfer_from_channel_state(&state).unwrap();
    assert_eq!((transfer.min(), transfer.max()), (1000.0, 3000.0));
    assert_eq!(transfer.classify(999.0), [10, 200, 30, 0]);
    assert_eq!(transfer.classify(1000.0), [10, 200, 30, 0]);
    assert_eq!(transfer.classify(2000.0)[3], 64);
    assert_eq!(transfer.classify(3000.0), [10, 200, 30, 127]);
    assert_eq!(transfer.classify(60000.0), [10, 200, 30, 127]);
    let mut degenerate = state;
    degenerate.window = ChannelWindow {
        start: 5.0,
        end: 5.0,
    };
    assert!(palace_transfer_from_channel_state(&degenerate).is_err());
}

/// Channel edits change what the demand route displays: zero opacity empties the frame and
/// its first-opacity surface, and a raised window start finds less volume than the default.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn channel_state_drives_the_displayed_demand_frame() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0, 0, 0],
        extent_xyz: [1, 1, 1],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let hits = |frame: &palace_core::gpu::PortableFrameAttachments| {
        frame
            .first_opacity_distance
            .iter()
            .filter(|distance| distance.is_finite())
            .count()
    };
    let layer = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
    let default_frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
    let default_hits = hits(&default_frame);
    assert!(default_hits > 0);

    let mut state = ChannelState {
        enabled: true,
        color_srgb: [255, 51, 85],
        window: ChannelWindow::new(0.0, 65535.0).unwrap(),
        opacity: 0.0,
        inverted: false,
        volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
        isosurface_value: 32767.5,
    };
    session.set_channel_state(layer, 0, state.clone()).unwrap();
    let transparent = render_demand_driven_scene_camera_draw(&session, request).unwrap();
    assert_eq!(
        hits(&transparent),
        0,
        "zero opacity must leave no first-opacity surface"
    );
    assert!(transparent.rgba.chunks_exact(4).all(|pixel| pixel[3] == 0));

    state.opacity = 1.0;
    state.window = ChannelWindow::new(20000.0, 65535.0).unwrap();
    session.set_channel_state(layer, 0, state).unwrap();
    let raised = render_demand_driven_scene_camera_draw(&session, request).unwrap();
    assert!(
            hits(&raised) < default_hits,
            "a window starting at 20000 must find less volume than [0, 65535]: {} against {default_hits}",
            hits(&raised)
        );
}

/// A second image layer reads its own dataset and is rendered in its own box. The
/// two-channel gradient fixture (16x16x8 voxels at 0.25x0.25x0.5 um) sits in the corner of
/// the cells fixture's box; with the cells layer silenced (opacity 0, which leaves it in
/// the scene) the demand frame's first-opacity surface exists exactly on rays that cross
/// the gradient's box, and its colour is the gradient channels' own.
///
/// Adding a layer also changes the scene-wide step (the finest layer's) and the union box,
/// so a byte comparison against the one-layer frame would differ on every ray for reasons
/// that have nothing to do with compositing; the silenced-layer frame is the exact test.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn demand_scene_renders_a_second_layer_from_its_own_dataset_in_its_own_box() {
    let cells =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let gradient =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/two-channel-gradient.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&cells).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let first = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
    let second = session.add_portable_image_layer(&gradient).unwrap();
    let mut silent = session
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .unwrap()
        .image_layers[0]
        .channels[0]
        .state
        .clone();
    silent.opacity = 0.0;
    session.set_channel_state(first, 0, silent).unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 128,
        height: 96,
        orbit_x: 30,
        orbit_y: -20,
        // Pulled back (zoom above one moves the eye out) so the whole cells box, corner
        // included, is in the frame.
        zoom: 1.5,
    };
    let (frame, rays) = demand_driven_scene_camera_draw_with_rays(&session, request).unwrap();
    let transform = session.portable_layer_level_transform(second, 0).unwrap();
    let (minimum, maximum) = layer_world_box(transform, [0; 3], [16, 16, 8]);
    let mut crossing = 0_usize;
    let mut hits = 0_usize;
    for pixel in 0..rays.len() {
        let crosses = rays[pixel]
            .clipped_to_aabb(minimum, maximum)
            .is_some_and(|clipped| clipped.far() > clipped.near());
        crossing += usize::from(crosses);
        let depth = frame.first_opacity_distance[pixel];
        let colour = &frame.rgba[pixel * 4..pixel * 4 + 4];
        if depth.is_finite() {
            hits += 1;
            assert!(
                crosses,
                "pixel {pixel} has a surface at {depth} but its ray misses the second layer's box"
            );
            // Red ramps along x, green along y; the silenced cells layer adds no blue.
            assert!(
                colour[3] > 0 && colour[2] == 0 && (colour[0] > 0 || colour[1] > 0),
                "pixel {pixel}: {colour:?}"
            );
        } else {
            assert_eq!(colour[3], 0, "pixel {pixel} has colour without a surface");
        }
    }
    assert!(crossing > 0, "the camera must see the second layer's box");
    // The gradient is zero along its first column and row, so not every crossing ray finds
    // volume; most do.
    assert!(
        hits * 2 >= crossing,
        "{hits} hits on {crossing} crossing rays"
    );
    // And this is the scene route's frame — what the desktop and server display.
    let route = scene_route_frame(&session, request).unwrap();
    assert_eq!(route.renderer, RouteRenderer::Demand);
    assert_eq!(
        route.attachments.first_opacity_distance,
        frame.first_opacity_distance
    );
}

/// CPU oracle for picking against a route frame: the pixel's own ray and its own depth,
/// `+infinity` occluding nothing, and out-of-frame pixels refused.
#[test]
fn pick_in_route_frame_uses_the_pixels_own_ray_and_depth() {
    let frame = RouteFrame {
        attachments: palace_core::gpu::PortableFrameAttachments::new(
            2,
            1,
            vec![0; 8],
            vec![5.0, f32::INFINITY],
        )
        .unwrap(),
        rays: vec![
            newvolim_render::PickRay::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            newvolim_render::PickRay::new([0.0, 10.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
        ],
        renderer: RouteRenderer::Native,
    };
    let point = |id: u64, at: [f64; 3]| {
        Annotation::new(
            newvolim_scene::AnnotationId(id),
            "p",
            newvolim_scene::AnnotationGeometry::Point(at),
            [255, 216, 72],
        )
        .unwrap()
    };
    let near = point(1, [3.0, 0.0, 0.0]);
    let behind = point(2, [7.0, 0.0, 0.0]);
    let other_row = point(3, [7.0, 10.0, 0.0]);
    let all = [near.clone(), behind.clone(), other_row.clone()];
    let hit = pick_in_route_frame(&frame, 0, &all).unwrap().unwrap();
    assert_eq!((hit.annotation_id, hit.distance), (1, 3.0));
    assert_eq!(pick_in_route_frame(&frame, 0, &[behind]).unwrap(), None);
    let hit = pick_in_route_frame(&frame, 1, &all).unwrap().unwrap();
    assert_eq!((hit.annotation_id, hit.distance), (3, 7.0));
    assert!(pick_in_route_frame(&frame, 2, &all).is_err());
}

/// Place a point annotation exactly on a physical world ray at `distance` from its origin
/// and return its id. The point is not rounded to a voxel: the pick tests reason about
/// distances of hundredths of a micron either side of a first-opacity surface, and the pick
/// itself compares the exact closest-approach distance against the frame's `f32` depth.
pub(super) fn place_on_ray(
    session: &mut LocalSession,
    label: &str,
    origin: [f64; 3],
    direction: [f64; 3],
    distance: f64,
) -> u64 {
    let physical = std::array::from_fn(|axis| origin[axis] + direction[axis] * distance);
    session
        .add_point_annotation_physical(label, physical)
        .unwrap()
        .id
        .0
}

/// Entry and exit distances of a physical world ray through the fixture's level-zero box:
/// 128x128x32 voxels at 0.26x0.26x0.29 um with no translation, voxel-centred (half a voxel
/// either side of the first and last voxel positions), as `layer_world_box` builds it.
pub(super) fn fixture_box_crossing(origin: [f64; 3], direction: [f64; 3]) -> Option<(f64, f64)> {
    let spacing = [0.26, 0.26, 0.29];
    let minimum = spacing.map(|s| -0.5 * s);
    let maximum = [127.5 * 0.26, 127.5 * 0.26, 31.5 * 0.29];
    let mut near = 0.0_f64;
    let mut far = f64::INFINITY;
    for axis in 0..3 {
        if direction[axis].abs() < 1e-12 {
            if origin[axis] < minimum[axis] || origin[axis] > maximum[axis] {
                return None;
            }
            continue;
        }
        let first = (minimum[axis] - origin[axis]) / direction[axis];
        let second = (maximum[axis] - origin[axis]) / direction[axis];
        near = near.max(first.min(second));
        far = far.min(first.max(second));
    }
    (far >= near).then_some((near, far))
}

/// The pixel whose ray leaves the most room on both sides of the route's first-opacity
/// surface inside the fixture box, with that ray and its entry/surface/exit distances. The
/// annotations are placed exactly on the ray at half the room, so the margin against the
/// surface is half the room; 0.02 um of room keeps that margin three orders above the
/// `f32` depth's resolution at these distances. Little room is the fixture's nature: its
/// volume begins at the entry face on nearly every ray, so a route sampling every 0.13 um
/// puts its surface 0.065 um in, and the server's saturating transfer under a voxel.
pub(super) fn roomiest_pixel(
    pixels: usize,
    ray: impl Fn(usize) -> ([f64; 3], [f64; 3]),
    depth: impl Fn(usize) -> f64,
) -> (usize, [f64; 3], [f64; 3], f64, f64, f64) {
    let mut best: Option<(usize, [f64; 3], [f64; 3], f64, f64, f64, f64)> = None;
    for pixel in 0..pixels {
        let surface = depth(pixel);
        if !surface.is_finite() {
            continue;
        }
        let (origin, direction) = ray(pixel);
        let Some((near, far)) = fixture_box_crossing(origin, direction) else {
            continue;
        };
        let room = (surface - near).min(far - surface);
        if best.is_none_or(|current| room > current.6) {
            best = Some((pixel, origin, direction, near, surface, far, room));
        }
    }
    let (pixel, origin, direction, near, surface, far, room) =
        best.expect("the fixture camera must find volume on at least one ray");
    assert!(
        room >= 0.02,
        "no ray has 0.02 um of room on both sides of its surface (best {room})"
    );
    (pixel, origin, direction, near, surface, far)
}

/// The legacy pick against the server's own Vulkan frame: its paired attachment occludes an
/// annotation behind the first-opacity surface and admits one in front, at the pixel the
/// annotation projects to.
///
/// This asserted `None`, which every camera and depth defect found on 2026-09-19 satisfied.
/// Now that the depth is real and eye-relative and the NGFF bridge takes the physical Palace
/// ray into the annotation frame, it pins the contract instead.
#[test]
fn fixture_native_pick_uses_the_paired_palace_depth_and_ngff_bridge() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    let root = session
        .dataset_root()
        .expect("open must retain dataset root");
    let size = FrameSize::new(32, 24).unwrap();
    let controls = CameraControls::default();
    let attachments = render_local_zarr_with_camera_attachments(&root, size, controls).unwrap();
    let depth = attachments
        .ray_distance()
        .expect("fixture render must supply paired Palace depth");
    let palace_rays = palace_frame::camera_rays_for_local_zarr(&root, size, controls).unwrap();
    let physical_rays = palace_rays
        .iter()
        .map(|ray| {
            let bridged = session
                .palace_ray_to_physical(ray.origin.map(f64::from), ray.direction.map(f64::from))
                .unwrap();
            // Palace's frame is already physical, so the bridge's unit factor is one.
            assert!((bridged.physical_distance_per_palace_unit - 1.0).abs() < 1e-6);
            (bridged.ray.origin, bridged.ray.direction)
        })
        .collect::<Vec<_>>();
    let (index, origin, direction, near, surface, far) = roomiest_pixel(
        physical_rays.len(),
        |pixel| physical_rays[pixel],
        |pixel| f64::from(depth.distances()[pixel]),
    );
    let pixel = [(index % 32) as u32, (index / 32) as u32];

    let behind = place_on_ray(
        &mut session,
        "behind",
        origin,
        direction,
        surface + (far - surface) / 2.0,
    );
    assert_eq!(
        pick_local_dataset_annotation(&session, &root, size, controls, pixel, depth).unwrap(),
        None,
        "an annotation behind the first-opacity surface must be occluded"
    );
    let front_distance = near + (surface - near) / 2.0;
    let front = place_on_ray(&mut session, "front", origin, direction, front_distance);
    assert_ne!(front, behind);
    let hit = pick_local_dataset_annotation(&session, &root, size, controls, pixel, depth)
        .unwrap()
        .expect("an annotation in front of the first-opacity surface must be selectable");
    assert_eq!(hit.annotation_id, front);
    assert!(
        (hit.distance - front_distance).abs() < 0.5,
        "picked at {} for an annotation placed at {front_distance}",
        hit.distance
    );
}

#[test]
fn depth_cache_requires_an_exact_frame_tuple() {
    let root = PathBuf::from("dataset-a");
    let size = FrameSize::new(2, 1).unwrap();
    let controls = CameraControls::default();
    let depth = palace_png::RayDistanceFrame::new(2, 1, vec![1.0, f32::INFINITY]).unwrap();
    let mut cache = PickableDepthCache::default();
    cache.replace(root.clone(), size, controls, Some(&depth));

    assert_eq!(cache.depth_for(&root, size, controls), Some(depth));
    assert!(cache
        .depth_for(&root, FrameSize::new(1, 2).unwrap(), controls)
        .is_none());
    assert!(cache
        .depth_for(
            &root,
            size,
            CameraControls {
                orbit_delta: [1, 0],
                ..controls
            },
        )
        .is_none());
    assert!(cache
        .depth_for(Path::new("dataset-b"), size, controls)
        .is_none());
}

#[test]
fn fixture_palace_attachment_reaches_the_native_depth_aware_payload() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let attachments = render_local_zarr_with_camera_attachments(
        root,
        FrameSize::new(32, 24).unwrap(),
        CameraControls::default(),
    )
    .unwrap();
    let payload = FramePayload::palace_attachments(attachments).unwrap();
    assert_eq!((payload.width, payload.height), (32, 24));
    assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
    let pfm = payload
        .ray_distance_pfm_base64
        .expect("fixture render must preserve the paired Palace PFM");
    assert!(STANDARD
        .decode(pfm)
        .unwrap()
        .starts_with(b"Pf\n32 24\n-1.0\n"));
}

/// With its only image layer hidden, a session still answers every view: the browser plan
/// carries the camera and no layers, the 3D frame is the background with markers splatted
/// at the fitted camera's projection, and the 2D reply keeps the dataset geometry.
#[test]
fn hidden_image_layers_give_empty_frames_plans_and_slices_with_markers_on_top() {
    use newvolim_residency::points::{MarkerPoint, ProjectionCamera, EMPTY_FRAME_RGBA};
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let layer = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
    assert!(session.has_visible_image_layer());
    session.set_layer_visible(layer, false).unwrap();
    assert!(!session.has_visible_image_layer());
    assert!(!session.layer_channels()[0].visible);
    assert!(session.three_d_unrenderable().is_none());

    let request = NativePortableDrawRequest {
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 48,
        height: 40,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
        focus_xyz: None,
        orientation: None,
    };
    let plan = demand_scene_plan_only(&session, request, None).unwrap();
    assert!(plan.layers.is_empty() && plan.levels.is_empty());
    assert_eq!((plan.width, plan.height), (48, 40));
    let controls = CameraControls {
        orbit_delta: [0, 0],
        zoom: 1.0,
        focus_xyz: None,
        orientation: None,
    }
    .validate()
    .unwrap();
    let camera = session_marker_camera(&session, controls).unwrap();
    assert_eq!(ProjectionCamera::from(&plan.camera), camera);

    // The volume centre (voxel (15.5, 15.5, 7.5), unit spacing) lands mid-frame.
    let centre = [7.5_f32, 15.5, 15.5];
    let projected = camera.project(centre, 48, 40).unwrap();
    assert!((projected.pixel[0] - 23.5).abs() < 1.0 && (projected.pixel[1] - 19.5).abs() < 1.0);
    let marker = MarkerPoint {
        position_zyx: centre,
        radius_world: 0.0,
        radius_pixels: 3.0,
        rgba: [200, 10, 10, 255],
    };
    let frame = composite_scene_overlays(
        &session,
        request,
        empty_scene_frame(request).unwrap(),
        &newvolim_residency::points::MarkerSet {
            points: vec![marker],
            ..Default::default()
        },
        true,
        false,
    )
    .unwrap();
    let at = |x: f32, y: f32| {
        let index = (y.round() as usize * 48 + x.round() as usize) * 4;
        [
            frame.rgba[index],
            frame.rgba[index + 1],
            frame.rgba[index + 2],
            frame.rgba[index + 3],
        ]
    };
    assert!(at(projected.pixel[0], projected.pixel[1])[0] > 100);
    assert_eq!(at(0.0, 0.0), EMPTY_FRAME_RGBA);
    assert!(
        frame
            .first_opacity_distance
            .iter()
            .all(|value| *value == f32::INFINITY),
        "markers do not become pickable volume depth"
    );

    let (pngs, slices) = portable_orthogonal_slice_pngs_for_view(
        &session,
        Some([40, 3, 2]),
        [20, 10],
        [1.0; 3],
        None,
    )
    .unwrap();
    assert_eq!(slices.voxel_shape_xyz, [32, 32, 16]);
    assert_eq!(slices.crosshair_xyz, [31, 3, 2]);
    assert_eq!(slices.pyramid_shapes_xyz, vec![[32, 32, 16], [16, 16, 8]]);
    assert!(slices
        .planes
        .iter()
        .all(|(w, h, rgba)| (*w, *h) == (20, 10) && rgba.iter().all(|byte| *byte == 0)));
    assert!(pngs.iter().all(|png| png.starts_with(b"\x89PNG")));

    session.set_layer_visible(layer, true).unwrap();
    assert!(!demand_scene_plan_only(&session, request, None)
        .unwrap()
        .layers
        .is_empty());
}
