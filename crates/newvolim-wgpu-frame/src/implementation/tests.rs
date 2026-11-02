// rust-refactor: test-only
use super::*;
use super::common::{pack_page_location, OFFSET_BITS, PAGE_WORDS};
use newvolim_render::{
    NativePortableSceneInput, PortableAnnotationPrimitive, PortableAnnotationPrimitiveKind,
    PortableCameraControls, ProjectedAnnotationVertex,
};
#[test]
fn renderer_encodings_and_layout_invariants_hold() {
    assert_eq!(RayAxis::Y.output_dimensions([128, 64, 32]), [128, 32]);
    assert_eq!(pack_page_location(PAGE_WORDS - 1), (1 << OFFSET_BITS) - 1);
    assert_eq!(pack_page_location(PAGE_WORDS), 1 << OFFSET_BITS);
    assert_eq!(
        pack_page_location(PAGE_WORDS * 3 + 12),
        (3 << OFFSET_BITS) | 12
    );
    assert_eq!(
        encode_pgm(2, 1, &[1, 2]).unwrap(),
        b"P5\n2 1\n255\n\x01\x02"
    );
    assert_eq!(
        encode_ppm(1, 1, &[[1, 2, 3, 4]]).unwrap(),
        b"P6\n1 1\n255\n\x01\x02\x03"
    );
    assert_eq!(
        encode_pfm(1, 1, &[f32::INFINITY]).unwrap(),
        [b"Pf\n1 1\n-1.0\n".as_slice(), &f32::INFINITY.to_le_bytes()].concat()
    );
    let depth = encode_pfm(2, 2, &[1.0, 2.0, 3.0, f32::INFINITY]).unwrap();
    let header = b"Pf\n2 2\n-1.0\n";
    assert_eq!(&depth[..header.len()], header);
    let (value_bytes, remainder) = depth[header.len()..].as_chunks::<4>();
    assert!(remainder.is_empty());
    let values = value_bytes
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect::<Vec<_>>();
    assert_eq!(values, vec![3.0, f32::INFINITY, 1.0, 2.0]);
    assert_eq!(unpack_f16_pair(0x3c00_0000), [0.0, 1.0]);
    assert_eq!(unpack_f16_pair(0x3c00_3c00), [1.0, 1.0]);
    assert!(half_to_f32(0x7c00).is_infinite());
    assert_eq!(linear_to_srgb_byte(0.0), 0);
    assert_eq!(linear_to_srgb_byte(1.0), 255);
    assert_eq!(
        RenderTiming {
            adapter_device_ms: 2.5,
            setup_upload_ms: 3.25,
            dispatch_readback_ms: 4.0,
            warm_iterations: 3,
            warm_dispatch_ms: 6.0,
        }
        .warm_dispatch_ms,
        6.0
    );
}

#[test]
fn multi_page_direct_volume_is_flattened_at_the_fixed_page_boundary() {
    let transfer = TransferFunction {
        color_linear: [1.0, 1.0, 1.0],
        color_srgb: [255, 255, 255],
        window: [0.0, 3.0],
        opacity: 1.0,
        inverted: false,
    };
    let submission = PortablePageSubmission::from_uploads([
        PortablePageUpload {
            page: 0,
            words: vec![1; PAGE_WORDS],
        },
        PortablePageUpload {
            page: 1,
            words: vec![3],
        },
    ])
    .unwrap();
    let frame = NativePortableFrameInput::new(
        vec![NativeLayerDescriptor {
            layer_id: LayerId(0),
            page_offset: 0,
            page_count: 2,
            transform: LayerTransform::IDENTITY,
        }],
        submission,
    )
    .unwrap();
    let volume = NativePortableVolumeInput::new(
        frame,
        [PAGE_WORDS as u32 + 1, 1, 1],
        PortableScalarType::Uint16,
        PortableChannelTransfer {
            color_srgb: transfer.color_srgb,
            window_start: 0.0,
            window_end: 3.0,
            opacity: 1.0,
            inverted: false,
        },
    )
    .unwrap();
    let channels = portable_volume_u16_channels(&volume).unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].voxels.len(), PAGE_WORDS + 1);
    assert_eq!(channels[0].voxels[PAGE_WORDS - 1], 1);
    assert_eq!(channels[0].voxels[PAGE_WORDS], 3);
}

#[test]
fn scene_layer_records_preserve_ordered_absolute_page_and_transform_data() {
    let transfer = PortableChannelTransfer {
        color_srgb: [255, 0, 0],
        window_start: 0.0,
        window_end: 10.0,
        opacity: 0.5,
        inverted: false,
    };
    let first_transform = LayerTransform::IDENTITY;
    let second_transform = LayerTransform::new([2.0, 3.0, 4.0], [5.0, 6.0, 7.0]).unwrap();
    let mut scene = NativePortableSceneInput::new(
        NativePortableFrameInput::new(
            vec![
                NativeLayerDescriptor {
                    layer_id: LayerId(3),
                    page_offset: 0,
                    page_count: 1,
                    transform: first_transform,
                },
                NativeLayerDescriptor {
                    layer_id: LayerId(4),
                    page_offset: 1,
                    page_count: 1,
                    transform: second_transform,
                },
            ],
            PortablePageSubmission::from_uploads([
                PortablePageUpload {
                    page: 0,
                    words: vec![1; 8],
                },
                PortablePageUpload {
                    page: 1,
                    words: vec![2; 8],
                },
            ])
            .unwrap(),
        )
        .unwrap(),
        vec![
            newvolim_render::PortableSceneLayerInput {
                layer_id: LayerId(3),
                transform: first_transform,
                voxel_origin_xyz: [0, 0, 0],
                dimensions_xyz: [2, 2, 2],
                scalar_type: PortableScalarType::Uint16,
                channels: vec![newvolim_render::PortableVolumeChannel {
                    page_offset: 0,
                    page_count: 1,
                    transfer,
                }],
            },
            newvolim_render::PortableSceneLayerInput {
                layer_id: LayerId(4),
                transform: second_transform,
                voxel_origin_xyz: [9, 8, 7],
                dimensions_xyz: [2, 2, 2],
                scalar_type: PortableScalarType::Uint16,
                channels: vec![newvolim_render::PortableVolumeChannel {
                    page_offset: 1,
                    page_count: 1,
                    transfer,
                }],
            },
        ],
    )
    .unwrap();
    let packed = pack_portable_scene_layers(&scene).unwrap();
    let channels = pack_portable_scene_channels(&scene).unwrap();
    assert_eq!(&packed[..8], &[2, 2, 2, 1, 0, 0, 0, 0]);
    assert_eq!(&packed[32..40], &[2, 2, 2, 1, 9, 8, 7, 1]);
    assert_eq!(&channels[..2], &[0, 1]);
    assert_eq!(&channels[8..10], &[1, 1]);
    assert_eq!(channels[5], 1.0_f32.to_bits());
    assert_eq!(channels[6], 0.0_f32.to_bits());
    assert_eq!(
        packed[40..46],
        [
            2.0_f32.to_bits(),
            3.0_f32.to_bits(),
            4.0_f32.to_bits(),
            5.0_f32.to_bits(),
            6.0_f32.to_bits(),
            7.0_f32.to_bits()
        ]
    );
    let camera = newvolim_render::NativePortableSceneCameraDrawInput::new(
        newvolim_render::NativePortableSceneDrawInput::new(scene.clone(), [1, 1], Vec::new())
            .unwrap(),
        vec![newvolim_render::PortableWorldRay::new([0.5, 0.5, -1.0], [0.0, 0.0, 1.0]).unwrap()],
    )
    .unwrap();
    // Voxel-centred box: the first layer's two z voxels span local [-0.5, 1.5], entered by
    // a ray starting at z = -1 after 0.5 and left after 2.5.
    assert_eq!(
        portable_scene_ray_ranges(&camera).unwrap(),
        vec![[0.5, 2.5]]
    );
    let gpu_packet = prepare_portable_scene_gpu_packet(&camera).unwrap();
    assert_eq!(&gpu_packet.config[..5], &[1, 1, 2, 0.5_f32.to_bits(), 0]);
    assert_eq!(gpu_packet.page_table.len(), 16);
    assert_eq!(gpu_packet.page_table[0], 0);
    assert_eq!(gpu_packet.page_table[8], 1 << OFFSET_BITS);
    assert_eq!(gpu_packet.rays.len(), 8);
    assert_eq!(f32::from_bits(gpu_packet.rays[6]), 0.5);
    assert_eq!(f32::from_bits(gpu_packet.rays[7]), 2.5);
    scene.layers[1].voxel_origin_xyz = [u64::from(u32::MAX) + 1, 0, 0];
    assert!(pack_portable_scene_layers(&scene).is_err());
}

/// The typed packet test above is adapter-free; this opt-in check additionally asks the
/// local backend to validate the scene shader's resource layout and bounded world-ray loop.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn rotated_anisotropic_scene_samples_native_voxels() {
    let pose = newvolim_scene::RigidPlacement::new([0.5; 4], [100., -20., 30.]).unwrap();
    let transform = LayerTransform::new([2., 3., 4.], [5., 6., 7.])
        .unwrap()
        .with_placement(pose)
        .unwrap();
    let transfer = PortableChannelTransfer {
        color_srgb: [255, 0, 0],
        window_start: 0.,
        window_end: 1.,
        opacity: 1.,
        inverted: false,
    };
    let scene = NativePortableSceneInput::new(
        NativePortableFrameInput::new(
            vec![NativeLayerDescriptor {
                layer_id: LayerId(0),
                page_offset: 0,
                page_count: 1,
                transform,
            }],
            PortablePageSubmission::from_uploads([PortablePageUpload {
                page: 0,
                words: vec![1, 0],
            }])
            .unwrap(),
        )
        .unwrap(),
        vec![newvolim_render::PortableSceneLayerInput {
            layer_id: LayerId(0),
            transform,
            voxel_origin_xyz: [0; 3],
            dimensions_xyz: [2, 1, 1],
            scalar_type: PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer,
            }],
        }],
    )
    .unwrap();
    let rays = (0..2)
        .map(|x| {
            let origin = transform.voxel_to_world([x as f64, 0., -2.]);
            let direction = pose.rotate([0., 0., 1.]);
            newvolim_render::PortableWorldRay::new(origin, direction).unwrap()
        })
        .collect();
    let camera = newvolim_render::NativePortableSceneCameraDrawInput::new(
        newvolim_render::NativePortableSceneDrawInput::new(scene, [2, 1], Vec::new()).unwrap(),
        rays,
    )
    .unwrap();
    let rendered = render_portable_scene_camera_draw(&camera, 0).unwrap();
    assert!(rendered.rgba[0][0] > 0 && rendered.rgba[0][3] > 0);
    assert_eq!(rendered.rgba[1], [0; 4]);
    assert!(rendered.ray_distances[0].is_finite());
    assert!(rendered.ray_distances[1].is_infinite());
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn scene_shader_compiles_on_a_local_adapter() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    let (device, _) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .unwrap();
    let error_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("newvolim scene shader validation"),
        source: wgpu::ShaderSource::Wgsl(SCENE_SHADER.into()),
    });
    let _pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("newvolim scene shader validation"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    assert!(pollster::block_on(error_scope.pop()).is_none());
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn scene_camera_draw_executes_a_world_ray_through_a_static_page() {
    let transfer = PortableChannelTransfer {
        color_srgb: [255, 0, 0],
        window_start: 0.0,
        window_end: 1.0,
        opacity: 1.0,
        inverted: false,
    };
    let scene = NativePortableSceneInput::new(
        NativePortableFrameInput::new(
            vec![NativeLayerDescriptor {
                layer_id: LayerId(0),
                page_offset: 0,
                page_count: 1,
                transform: LayerTransform::IDENTITY,
            }],
            PortablePageSubmission::from_uploads([PortablePageUpload {
                page: 0,
                words: vec![1],
            }])
            .unwrap(),
        )
        .unwrap(),
        vec![newvolim_render::PortableSceneLayerInput {
            layer_id: LayerId(0),
            transform: LayerTransform::IDENTITY,
            voxel_origin_xyz: [0, 0, 0],
            dimensions_xyz: [1, 1, 1],
            scalar_type: PortableScalarType::Uint16,
            channels: vec![newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer,
            }],
        }],
    )
    .unwrap();
    let front_annotation = PortableAnnotationPrimitive {
        kind: PortableAnnotationPrimitiveKind::Point,
        annotation_id: 1,
        color_srgb: [0, 255, 0],
        radius: 1.0,
        vertices: [ProjectedAnnotationVertex {
            pixel: [0.0, 0.0],
            ray_distance: 0.0,
        }; 3],
    };
    let behind_annotation = PortableAnnotationPrimitive {
        kind: PortableAnnotationPrimitiveKind::Point,
        annotation_id: 2,
        color_srgb: [0, 0, 255],
        radius: 1.0,
        vertices: [ProjectedAnnotationVertex {
            pixel: [0.0, 0.0],
            ray_distance: f32::MAX,
        }; 3],
    };
    let annotation_words = front_annotation
        .words()
        .into_iter()
        .chain(behind_annotation.words())
        .collect();
    let camera = newvolim_render::NativePortableSceneCameraDrawInput::new(
        newvolim_render::NativePortableSceneDrawInput::new(scene, [1, 1], annotation_words)
            .unwrap(),
        vec![
            // Through the single voxel's position: layer boxes are voxel-centred, so the voxel
            // spans [-0.5, 0.5] and (0.5, 0.5) would sit on its edge.
            newvolim_render::PortableWorldRay::new([0.0, 0.0, -1.0], [0.0, 0.0, 1.0]).unwrap(),
        ],
    )
    .unwrap();
    let rendered = render_portable_scene_camera_draw(&camera, 0).unwrap();
    assert_eq!(rendered.rgba.len(), 1);
    assert!(
        rendered.rgba[0][1] > 0
            && rendered.rgba[0][0] == 0
            && rendered.rgba[0][2] == 0
            && rendered.rgba[0][3] > 0
    );
    assert!(rendered.ray_distances[0].is_finite());
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn scene_camera_draw_composites_later_overlapping_layer_over_earlier_layer() {
    let transfer = |color_srgb| PortableChannelTransfer {
        color_srgb,
        window_start: 0.0,
        window_end: 1.0,
        opacity: 1.0,
        inverted: false,
    };
    let scene = NativePortableSceneInput::new(
        NativePortableFrameInput::new(
            vec![
                NativeLayerDescriptor {
                    layer_id: LayerId(0),
                    page_offset: 0,
                    page_count: 1,
                    transform: LayerTransform::IDENTITY,
                },
                NativeLayerDescriptor {
                    layer_id: LayerId(1),
                    page_offset: 1,
                    page_count: 1,
                    transform: LayerTransform::IDENTITY,
                },
            ],
            PortablePageSubmission::from_uploads([
                PortablePageUpload {
                    page: 0,
                    words: vec![1],
                },
                PortablePageUpload {
                    page: 1,
                    words: vec![1],
                },
            ])
            .unwrap(),
        )
        .unwrap(),
        vec![
            newvolim_render::PortableSceneLayerInput {
                layer_id: LayerId(0),
                transform: LayerTransform::IDENTITY,
                voxel_origin_xyz: [0, 0, 0],
                dimensions_xyz: [1, 1, 1],
                scalar_type: PortableScalarType::Uint16,
                channels: vec![newvolim_render::PortableVolumeChannel {
                    page_offset: 0,
                    page_count: 1,
                    transfer: transfer([255, 0, 0]),
                }],
            },
            newvolim_render::PortableSceneLayerInput {
                layer_id: LayerId(1),
                transform: LayerTransform::IDENTITY,
                voxel_origin_xyz: [0, 0, 0],
                dimensions_xyz: [1, 1, 1],
                scalar_type: PortableScalarType::Uint16,
                channels: vec![newvolim_render::PortableVolumeChannel {
                    page_offset: 1,
                    page_count: 1,
                    transfer: transfer([0, 255, 0]),
                }],
            },
        ],
    )
    .unwrap();
    let camera = newvolim_render::NativePortableSceneCameraDrawInput::new(
        newvolim_render::NativePortableSceneDrawInput::new(scene, [1, 1], Vec::new()).unwrap(),
        vec![
            // Through the single voxel's position: layer boxes are voxel-centred, so the voxel
            // spans [-0.5, 0.5] and (0.5, 0.5) would sit on its edge.
            newvolim_render::PortableWorldRay::new([0.0, 0.0, -1.0], [0.0, 0.0, 1.0]).unwrap(),
        ],
    )
    .unwrap();
    let pixel = render_portable_scene_camera_draw(&camera, 0).unwrap().rgba[0];
    assert!(pixel[1] > 0 && pixel[0] == 0 && pixel[3] > 0);
}

/// Requires a local adapter because it validates the compiled WGPU channel loop, not merely
/// the typed packet boundary. Two opaque channels must contribute linear red and green to
/// the same ray sample instead of one static page shadowing the other.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn direct_portable_draw_composites_ordered_channel_ranges() {
    let transfer = |color_srgb| PortableChannelTransfer {
        color_srgb,
        window_start: 0.0,
        window_end: 1.0,
        opacity: 1.0,
        inverted: false,
    };
    let pages = PortablePageSubmission::from_uploads([
        PortablePageUpload {
            page: 0,
            words: vec![1; 64],
        },
        PortablePageUpload {
            page: 1,
            words: vec![1; 64],
        },
    ])
    .unwrap();
    let frame = NativePortableFrameInput::new(
        vec![NativeLayerDescriptor {
            layer_id: LayerId(0),
            page_offset: 0,
            page_count: 2,
            transform: LayerTransform::IDENTITY,
        }],
        pages,
    )
    .unwrap();
    let volume = NativePortableVolumeInput::new_channels(
        frame,
        [4, 4, 4],
        PortableScalarType::Uint16,
        vec![
            newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer: transfer([255, 0, 0]),
            },
            newvolim_render::PortableVolumeChannel {
                page_offset: 1,
                page_count: 1,
                transfer: transfer([0, 255, 0]),
            },
        ],
    )
    .unwrap();
    let draw = NativePortableDrawInput::new(
        volume,
        [4, 4],
        PortableCameraControls::new([0, 0], 1.0).unwrap(),
        Vec::new(),
    )
    .unwrap();
    let rendered = render_portable_draw(&draw, RayAxis::Z, 1.0, 0).unwrap();
    assert!(rendered
        .rgba
        .iter()
        .all(|pixel| pixel[0] > 0 && pixel[1] > 0));
    assert!(rendered
        .rgba
        .iter()
        .all(|pixel| pixel[2] == 0 && pixel[3] > 0));
}

/// Requires a real local WGPU adapter, so ordinary portable unit suites leave it opt-in.
/// It specifically covers the non-default camera branch: every pixel gets an independent
/// ray rather than falling back to the legacy axis recorder.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn camera_packet_marches_nondefault_per_pixel_rays() {
    let transfer = TransferFunction {
        color_linear: [1.0, 0.0, 0.0],
        color_srgb: [255, 0, 0],
        window: [0.0, 1.0],
        opacity: 1.0,
        inverted: false,
    };
    let volume = direct_volume_input(&[1; 8], [2, 2, 2], transfer).unwrap();
    let draw = NativePortableDrawInput::new(
        volume,
        [2, 2],
        PortableCameraControls::new([13, -7], 1.2).unwrap(),
        Vec::new(),
    )
    .unwrap();
    let rays = [
        [0.5, 0.5, -1.0],
        [1.5, 0.5, -1.0],
        [0.5, 1.5, -1.0],
        [1.5, 1.5, -1.0],
    ]
    .into_iter()
    .map(|origin_xyz| newvolim_render::PortableCameraRay {
        origin_xyz,
        direction_xyz: [0.0, 0.0, 1.0],
    })
    .collect();
    let input = NativePortableCameraDrawInput::new(draw, rays).unwrap();
    let frame = render_portable_camera_draw(&input, 0).unwrap();
    assert_eq!(frame.rgba.len(), 4);
    assert!(frame.rgba.iter().all(|pixel| pixel[3] > 0));
    assert!(frame
        .ray_distances
        .iter()
        .all(|distance| distance.is_finite()));
}
