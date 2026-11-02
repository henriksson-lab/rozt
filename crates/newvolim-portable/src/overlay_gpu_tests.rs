//! Compare resident-image overlay resolve with the existing CPU geometry/composite oracle.
use crate::session::LocalSession;
use newvolim_render::overlay::*;
use palace_core::gpu::PortableFrameAttachments;
use palace_wgpu::scene_overlays::SceneOverlayRenderer;

#[test]
#[ignore = "requires a local WGPU adapter"]
fn gpu_scene_overlay_matches_cpu_for_masks_markers_trails_and_transparency() {
    let session = LocalSession::default();
    let runtime = session.portable_recorder().expect("local GPU");
    let (device, queue) = runtime.device_queue();
    let renderer = SceneOverlayRenderer::new(device);
    let camera = ProjectionCamera {
        origin: [-10., 2., 2.],
        forward: [1., 0., 0.],
        right: [0., 0., 1.],
        up: [0., 1., 0.],
        focal_scale: 0.5,
    };
    let mask = MaskVolume {
        cache_id: 1,
        placement: newvolim_protocol::RigidPlacement::IDENTITY,
        dimensions_xyz: [4, 4, 2],
        occupied_min_xyz: [0; 3],
        occupied_max_xyz: [4, 4, 2],
        voxel_size_xyz: [1.; 3],
        occupancy: vec![255; 4].into(),
        palette_indices: Vec::new().into(),
        palette: Vec::new().into(),
        rgba: [200, 20, 10, 180],
        shaded: true,
        surface_only: false,
        exclude_volume_boundary: false,
    };
    let mut masks = Vec::new();
    for (shift, rgba) in [
        (4., [200, 20, 10, 180]),
        (2., [20, 200, 10, 111]),
        (6., [10, 20, 200, 70]),
        (-1., [255, 0, 255, 0]),
        (0., [90, 10, 200, 160]),
    ] {
        let mut m = mask.clone();
        m.placement.translation_xyz = [0., 0., shift];
        m.rgba = rgba;
        masks.push(m);
    }
    let points = vec![
        MarkerPoint {
            position_zyx: [1., 2., 2.],
            radius_world: 0.4,
            radius_pixels: 2.,
            rgba: [250, 30, 90, 111],
        },
        MarkerPoint {
            position_zyx: [5., 1., 1.],
            radius_world: 0.,
            radius_pixels: 0.6,
            rgba: [0, 255, 255, 255],
        },
    ];
    let segments = vec![MarkerSegment {
        from_zyx: [4., 0., 0.],
        to_zyx: [4., 4., 4.],
        width_pixels: 1.5,
        rgba: [40, 80, 200, 110],
    }];
    let mut categorical = mask.clone();
    categorical.palette_indices = (0..32).map(|i| i % 3).collect::<Vec<_>>().into();
    categorical.palette = vec![[0; 4], [200, 90, 10, 120], [10, 90, 200, 210]].into();
    categorical.surface_only = true;
    categorical.exclude_volume_boundary = true;
    let cases = [
        MarkerSet {
            masks: masks.clone(),
            ..Default::default()
        },
        MarkerSet {
            points: points.clone(),
            segments: segments.clone(),
            ..Default::default()
        },
        MarkerSet {
            points,
            segments,
            masks,
            ..Default::default()
        },
        MarkerSet::default(),
        MarkerSet {
            masks: vec![categorical],
            ..Default::default()
        },
    ];
    for (case, set) in cases.iter().enumerate() {
        let packet =
            crate::render::palace::prepare_palace_scene_overlay(64, 48, &camera, set).unwrap();
        for alpha in [0u8, 120, 255] {
            for distance in [9., 10.0001, 13., 17., f32::INFINITY] {
                let mut rgba = Vec::new();
                for i in 0..64 * 48 {
                    rgba.extend([13 + (i % 127) as u8, 37, 90, alpha]);
                }
                let depth = vec![distance; 64 * 48];
                let mut expected = rgba.clone();
                overlay_marker_set_with_volume_depth(&mut expected, &depth, 64, 48, &camera, set)
                    .unwrap();
                let base = PortableFrameAttachments::new(64, 48, rgba, depth.clone()).unwrap();
                let actual = renderer
                    .composite_reference_frame(device, queue, &base, &packet)
                    .unwrap();
                assert_eq!(actual.first_opacity_distance, depth);
                let mismatch = actual
                    .rgba
                    .iter()
                    .zip(&expected)
                    .enumerate()
                    .find(|(_, (a, b))| a.abs_diff(**b) > 1);
                assert!(
                    mismatch.is_none(),
                    "case={case}, alpha={alpha}, distance={distance}, mismatch={mismatch:?}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn gpu_scene_overlay_exact_depth_ties_keep_layer_order() {
    use palace_core::gpu::scene_overlay::{SceneOverlayKind, SceneOverlayPacket, SceneOverlayPass};
    let session = LocalSession::default();
    let runtime = session.portable_recorder().unwrap();
    let (device, queue) = runtime.device_queue();
    let renderer = SceneOverlayRenderer::new(device);
    let layers = SceneOverlayPacket::new(
        100,
        1,
        1,
        vec![SceneOverlayPass::new(
            SceneOverlayKind::OrderedLayers,
            vec![
                0,
                5f32.to_bits(),
                u32::from_le_bytes([240, 10, 0, 255]),
                5f32.to_bits(),
                u32::from_le_bytes([10, 20, 30, 255]),
            ]
            .into(),
            1,
        )
        .unwrap()],
    )
    .unwrap();
    let base = PortableFrameAttachments::new(1, 1, vec![0, 100, 200, 255], vec![5.]).unwrap();
    let result = renderer
        .composite_reference_frame(device, queue, &base, &layers)
        .unwrap();
    assert_eq!(result.rgba, [10, 20, 30, 255]);
    assert_eq!(result.first_opacity_distance, [5.]);
    let mask = SceneOverlayPacket::new(
        101,
        1,
        1,
        vec![SceneOverlayPass::new(
            SceneOverlayKind::MaskSamples,
            vec![
                0,
                5f32.to_bits(),
                u32::from_le_bytes([100, 0, 0, 128]),
                1f32.to_bits(),
            ]
            .into(),
            1,
        )
        .unwrap()],
    )
    .unwrap();
    let base = PortableFrameAttachments::new(1, 1, vec![0, 100, 0, 128], vec![5.]).unwrap();
    let result = renderer
        .composite_reference_frame(device, queue, &base, &mask)
        .unwrap();
    assert_eq!(result.rgba, [67, 33, 0, 192]);
    assert_eq!(result.first_opacity_distance, [5.]);
}
