//! The contract between newvolim UI, local renderers, and frame servers.
//!
//! Extents are physical pixels, never CSS pixels. Colour encoding and the meaning of the depth
//! attachment are explicit, so a streamed palace Vulkan frame and a direct WebGPU frame cannot
//! silently disagree.

pub mod overlay;
pub mod planner;
pub mod registry;

pub use registry::{
    AnnotationPrimitiveCapabilities, CapabilityVersion, OverlayDescriptor, OverlayDiscovery,
    OverlayLoadContext, OverlayLoadFailure, OverlayLoaderAdapter, OverlayPluginId, OverlayRegistry,
    RenderExtensions, RenderRegistryError, RendererDescriptor, RendererExecution, RendererId,
    RendererRegistry, BUILTIN_OVERLAYS, BUILTIN_RENDERERS,
};

mod composition;
pub use composition::{
    composite_additive_channels, composite_ordered_layers, composite_portable_scene_samples,
    CompositionDepthMode, CompositionEntry, CompositionError, CompositionOwner, CompositionPlan,
    CompositionSemantic, ExecutedComposition, LayerCompositeError,
};

mod contracts;
pub use contracts::{
    native_layer_descriptors, ColorEncoding, ColorFormat, DepthAttachment, FrameProgress,
    ImageLayerRenderRequest, LayerRenderError, LayerRenderLimits, LayerRenderPlan,
    NativeLayerDescriptor, NativePortableCameraDrawInput, NativePortableDrawInput,
    NativePortableFrameInput, NativePortableSceneCameraDrawInput, NativePortableSceneDrawInput,
    NativePortableSceneInput, NativePortableVolumeInput, PhysicalExtent, PortableCameraControls,
    PortableCameraRay, PortableChannelTransfer, PortableLayerRay, PortablePageSubmission,
    PortablePageUpload, PortableScalarType, PortableSceneLayerInput, PortableVolumeChannel,
    PortableWorldRay, RayDistance, RayDistanceError, RenderContractError, RenderGeneration,
    RenderRequest, RenderTarget, SelectedChannel,
};

mod packets;
pub use packets::{
    Admission, BrickKey, BrickLocation, BrickPool, BrickPoolError, BrickResidency, FrameDescriptor,
    RenderAdmission,
};

mod annotations;
#[cfg(test)]
pub use annotations::{
    annotation_overlay, pick_annotation_overlays, pick_annotation_overlays_at_depth,
    project_annotation_overlays, AnnotationOverlay,
};
pub use annotations::{
    annotation_primitive_batch, pick_annotation_primitive_batch, pick_annotation_primitive_batch_where,
    project_annotation_primitive_span_into, AnnotationPick, AnnotationPrimitiveBatch,
    AnnotationPrimitiveBatchBuilder, AnnotationPrimitiveSpan, AnnotationProjectionError,
    AnnotationProjector, OverlayError, OverlayPrimitive, OverlayStyle, PickError, PickRay,
    PortableAnnotationPrimitive, PortableAnnotationPrimitiveKind, ProjectedAnnotationVertex,
    TRACE_GRAPH_LINE_SCREEN_RADIUS, TRACE_GRAPH_NODE_SCREEN_RADIUS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_scene::{
        Annotation, AnnotationGeometry, AnnotationId, ChannelState, LayerId, LayerTransform,
        PhysicalVec3,
    };

    #[test]
    fn mapped_primitive_spans_preserve_style_and_roll_back_failed_placement() {
        let geometry = AnnotationGeometry::Polyline(vec![[1., 2., 3.], [4., 5., 6.], [7., 8., 9.]]);
        let mut source = AnnotationPrimitiveBatchBuilder::default();
        source
            .append_source(
                AnnotationId(8),
                [&geometry],
                [10, 20, 30],
                0.8,
                true,
                true,
                OverlayStyle::new(1., 0.25).unwrap(),
            )
            .unwrap();
        let source = source.finish();
        let span = source.spans()[0];
        let mut placed = AnnotationPrimitiveBatchBuilder::default();
        placed
            .append_mapped_span(
                &source,
                span,
                AnnotationId(42),
                |[x, y, z]| [-y + 10., x + 20., z + 30.],
                Some([90, 80, 70]),
                0.5,
            )
            .unwrap();
        assert!(placed
            .append_mapped_span(
                &source,
                span,
                AnnotationId(43),
                |p| if p[0] > 5. { [f64::NAN; 3] } else { p },
                None,
                1.
            )
            .is_err());
        assert!(placed
            .append_mapped_span(
                &AnnotationPrimitiveBatch::default(),
                span,
                AnnotationId(44),
                |p| p,
                None,
                1.
            )
            .is_err());
        let placed = placed.finish();
        assert_eq!(placed.spans().len(), 1);
        assert_eq!(placed.primitives().len(), source.primitives().len());
        assert_eq!(placed.spans()[0].annotation_id(), AnnotationId(42));
        assert_eq!(placed.spans()[0].opacity(), 0.4);
        assert!(placed.spans()[0].draw_through_volume());
        match (placed.primitives()[0], source.primitives()[0]) {
            (
                OverlayPrimitive::Segment {
                    start,
                    end,
                    radius,
                    color_srgb,
                },
                OverlayPrimitive::Segment {
                    radius: original_radius,
                    ..
                },
            ) => {
                assert_eq!(start, [8., 21., 33.]);
                assert_eq!(end, [5., 24., 36.]);
                assert_eq!(radius, original_radius);
                assert_eq!(color_srgb, [90, 80, 70]);
            }
            _ => panic!("expected vessel segments"),
        }
        assert_eq!(source.spans()[0].annotation_id(), AnnotationId(8));
    }

    #[test]
    fn composition_plan_requires_exactly_one_declared_owner() {
        let semantic = CompositionSemantic::MaskVolumes;
        assert_eq!(
            CompositionPlan::new([
                CompositionEntry {
                    semantic,
                    owner: CompositionOwner::Backend,
                    depth_mode: CompositionDepthMode::IntegratedVolume,
                },
                CompositionEntry {
                    semantic,
                    owner: CompositionOwner::FinalCompositor,
                    depth_mode: CompositionDepthMode::DepthTested,
                },
            ]),
            Err(CompositionError::PlannedMultipleTimes(semantic))
        );
        let plan = CompositionPlan::new([CompositionEntry {
            semantic,
            owner: CompositionOwner::Backend,
            depth_mode: CompositionDepthMode::IntegratedVolume,
        }])
        .unwrap();
        let mut executed = ExecutedComposition::default();
        executed.consumed(semantic, CompositionOwner::Backend);
        assert_eq!(plan.verify(&executed), Ok(()));
        executed.consumed(semantic, CompositionOwner::Backend);
        assert_eq!(
            plan.verify(&executed),
            Err(CompositionError::ConsumedMultipleTimes(semantic))
        );
    }

    #[test]
    fn portable_page_submission_is_fixed_ordered_and_bounded() {
        let submission = PortablePageSubmission::from_uploads([
            PortablePageUpload {
                page: 2,
                words: vec![9],
            },
            PortablePageUpload {
                page: 0,
                words: vec![7],
            },
        ])
        .unwrap();
        assert_eq!(submission.pages, [vec![7], vec![], vec![9], vec![]]);
        assert!(matches!(
            PortablePageSubmission::from_uploads([
                PortablePageUpload {
                    page: 0,
                    words: vec![],
                },
                PortablePageUpload {
                    page: 0,
                    words: vec![],
                },
            ]),
            Err(LayerRenderError::DuplicatePortablePage { page: 0 })
        ));
    }

    #[test]
    fn portable_frame_input_requires_contiguous_ordered_descriptor_ranges() {
        let pages = PortablePageSubmission::from_uploads([]).unwrap();
        let descriptor = |page_offset, page_count| NativeLayerDescriptor {
            layer_id: LayerId(9),
            page_offset,
            page_count,
            transform: LayerTransform::IDENTITY,
        };
        assert!(NativePortableFrameInput::new(vec![descriptor(0, 1)], pages.clone()).is_ok());
        assert!(matches!(
            NativePortableFrameInput::new(vec![descriptor(1, 1)], pages),
            Err(LayerRenderError::PortableDescriptorPageRange {
                layer_id: LayerId(9),
                ..
            })
        ));
    }

    #[test]
    fn direct_portable_volume_retains_dimensions_scalar_type_and_exact_word_count() {
        let pages = PortablePageSubmission::from_uploads([PortablePageUpload {
            page: 0,
            words: vec![1; 8],
        }])
        .unwrap();
        let frame = NativePortableFrameInput::new(
            vec![NativeLayerDescriptor {
                layer_id: LayerId(2),
                page_offset: 0,
                page_count: 1,
                transform: LayerTransform::IDENTITY,
            }],
            pages,
        )
        .unwrap();
        let transfer = PortableChannelTransfer {
            color_srgb: [1, 2, 3],
            window_start: 0.0,
            window_end: 16.0,
            opacity: 0.5,
            inverted: false,
        };
        let input = NativePortableVolumeInput::new(
            frame.clone(),
            [2, 2, 2],
            PortableScalarType::Uint16,
            transfer,
        )
        .unwrap();
        assert_eq!(input.scalar_type, PortableScalarType::Uint16);
        assert!(matches!(
            NativePortableDrawInput::new(
                input.clone(),
                [32, 32],
                PortableCameraControls::new([0, 0], 1.0).unwrap(),
                vec![0; 12],
            ),
            Err(LayerRenderError::PortableAnnotationWords { words: 12 })
        ));
        let draw = NativePortableDrawInput::new(
            input.clone(),
            [32, 32],
            PortableCameraControls::new([37, -19], 1.2).unwrap(),
            vec![0; PortableAnnotationPrimitive::WORDS],
        )
        .unwrap();
        assert_eq!(draw.volume, input);
        assert_eq!(draw.camera.orbit_delta, [37, -19]);
        let rays = vec![
            PortableCameraRay {
                origin_xyz: [0.0, 0.0, -1.0],
                direction_xyz: [0.0, 0.0, 1.0],
            };
            32 * 32
        ];
        assert_eq!(
            NativePortableCameraDrawInput::new(draw.clone(), rays.clone())
                .unwrap()
                .rays,
            rays
        );
        assert_eq!(
            NativePortableCameraDrawInput::new_with_voxel_origin(
                draw.clone(),
                [7, 8, 9],
                rays.clone(),
            )
            .unwrap()
            .voxel_origin_xyz,
            [7, 8, 9]
        );
        assert!(matches!(
            NativePortableCameraDrawInput::new(draw.clone(), vec![]),
            Err(LayerRenderError::PortableCameraRayCount { .. })
        ));
        let mut invalid_rays = rays;
        invalid_rays[0].direction_xyz = [0.0, 0.0, 0.0];
        assert!(matches!(
            NativePortableCameraDrawInput::new(draw, invalid_rays),
            Err(LayerRenderError::PortableCameraRay)
        ));
        assert!(matches!(
            PortableCameraControls::new([0, 0], 0.1),
            Err(LayerRenderError::PortableDrawCamera { .. })
        ));
        assert!(matches!(
            NativePortableVolumeInput::new(frame, [2, 2, 3], PortableScalarType::Uint16, transfer,),
            Err(LayerRenderError::PortableVolumeWordCount { .. })
        ));
    }

    #[test]
    fn portable_world_ray_keeps_physical_parameterization_across_layer_transforms() {
        let world = PortableWorldRay::new([12.0, 23.0, 40.0], [0.0, 0.0, 1.0]).unwrap();
        let layer = world.to_layer(
            LayerTransform::new([0.5, 0.5, 5.0], [10.0, 20.0, 30.0]).unwrap(),
            [3, 4, 1],
        );
        assert_eq!(layer.origin_xyz, [1.0, 2.0, 1.0]);
        assert_eq!(layer.direction_xyz, [0.0, 0.0, 0.2]);
        assert!(matches!(
            PortableWorldRay::new([0.0; 3], [0.0; 3]),
            Err(LayerRenderError::PortableCameraRay)
        ));
    }

    #[test]
    fn portable_scene_packet_keeps_ordered_layer_transforms_and_absolute_page_ranges() {
        let transfer = PortableChannelTransfer {
            color_srgb: [255, 0, 0],
            window_start: 0.0,
            window_end: 1.0,
            opacity: 1.0,
            inverted: false,
        };
        let first_transform = LayerTransform::IDENTITY;
        let second_transform = LayerTransform::new([2.0, 3.0, 4.0], [5.0, 6.0, 7.0]).unwrap();
        let frame = NativePortableFrameInput::new(
            vec![
                NativeLayerDescriptor {
                    layer_id: LayerId(1),
                    page_offset: 0,
                    page_count: 1,
                    transform: first_transform,
                },
                NativeLayerDescriptor {
                    layer_id: LayerId(2),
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
        .unwrap();
        let layers = vec![
            PortableSceneLayerInput {
                layer_id: LayerId(1),
                transform: first_transform,
                voxel_origin_xyz: [0, 0, 0],
                dimensions_xyz: [2, 2, 2],
                scalar_type: PortableScalarType::Uint16,
                channels: vec![PortableVolumeChannel {
                    page_offset: 0,
                    page_count: 1,
                    transfer,
                }],
            },
            PortableSceneLayerInput {
                layer_id: LayerId(2),
                transform: second_transform,
                voxel_origin_xyz: [9, 8, 7],
                dimensions_xyz: [2, 2, 2],
                scalar_type: PortableScalarType::Uint16,
                channels: vec![PortableVolumeChannel {
                    page_offset: 1,
                    page_count: 1,
                    transfer,
                }],
            },
        ];
        let scene = NativePortableSceneInput::new(frame, layers.clone()).unwrap();
        assert_eq!(scene.layers, layers);
        assert_eq!(scene.world_ray_step(), 0.5);
        assert_eq!(
            PortableWorldRay::new([7.0, 12.0, 19.0], [0.0, 0.0, 1.0])
                .unwrap()
                .to_layer(scene.layers[1].transform, scene.layers[1].voxel_origin_xyz),
            PortableLayerRay {
                origin_xyz: [-8.0, -6.0, -4.0],
                direction_xyz: [0.0, 0.0, 0.25],
            }
        );
        // Voxel-centred box: the two local z voxels span [-0.5, 1.5], which at 0.25 local units
        // per world unit is world [-2, 6] from this origin; the entry clamps to the ray's start.
        assert_eq!(
            scene.layers[1].world_ray_interval(
                PortableWorldRay::new([25.0, 33.0, 35.0], [0.0, 0.0, 1.0]).unwrap(),
            ),
            Some((0.0, 6.0))
        );
        assert_eq!(
            scene.layers[1].world_ray_interval(
                PortableWorldRay::new([1.0, 1.0, 1.0], [0.0, 0.0, 1.0]).unwrap(),
            ),
            None
        );
        let draw = NativePortableSceneDrawInput::new(scene, [2, 2], Vec::new()).unwrap();
        let rays = vec![PortableWorldRay::new([0.0; 3], [0.0, 0.0, 1.0]).unwrap(); 4];
        assert_eq!(
            NativePortableSceneCameraDrawInput::new(draw.clone(), rays.clone())
                .unwrap()
                .rays,
            rays
        );
        assert!(matches!(
            NativePortableSceneCameraDrawInput::new(draw, Vec::new()),
            Err(LayerRenderError::PortableCameraRayCount { .. })
        ));
    }

    #[test]
    fn portable_scene_samples_match_ordered_linear_layer_composition() {
        let red = PortableChannelTransfer {
            color_srgb: [255, 0, 0],
            window_start: 0.0,
            window_end: 1.0,
            opacity: 0.5,
            inverted: false,
        };
        let green = PortableChannelTransfer {
            color_srgb: [0, 255, 0],
            window_start: 0.0,
            window_end: 1.0,
            opacity: 0.5,
            inverted: false,
        };
        assert_eq!(
            composite_portable_scene_samples(&[(&[red], &[1.0]), (&[green], &[1.0])]).unwrap(),
            [0.25, 0.5, 0.0, 0.75]
        );
    }

    #[test]
    fn inverted_white_transfer_maps_black_to_white_and_white_to_black() {
        let transfer = PortableChannelTransfer {
            color_srgb: [255; 3],
            window_start: 0.0,
            window_end: 255.0,
            opacity: 1.0,
            inverted: true,
        };
        assert_eq!(
            composite_portable_scene_samples(&[(&[transfer], &[0.0])]).unwrap(),
            [1.0, 1.0, 1.0, 1.0]
        );
        assert_eq!(
            composite_portable_scene_samples(&[(&[transfer], &[255.0])]).unwrap(),
            [0.0; 4]
        );
    }

    #[test]
    fn direct_portable_volume_keeps_channel_page_ranges_and_transfers_explicit() {
        let transfer = |color_srgb| PortableChannelTransfer {
            color_srgb,
            window_start: 0.0,
            window_end: 7.0,
            opacity: 0.5,
            inverted: false,
        };
        let pages = PortablePageSubmission::from_uploads([
            PortablePageUpload {
                page: 0,
                words: vec![1; 8],
            },
            PortablePageUpload {
                page: 1,
                words: vec![2; 8],
            },
        ])
        .unwrap();
        let frame = NativePortableFrameInput::new(
            vec![NativeLayerDescriptor {
                layer_id: LayerId(3),
                page_offset: 0,
                page_count: 2,
                transform: LayerTransform::IDENTITY,
            }],
            pages,
        )
        .unwrap();
        let channels = vec![
            PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer: transfer([255, 0, 0]),
            },
            PortableVolumeChannel {
                page_offset: 1,
                page_count: 1,
                transfer: transfer([0, 255, 0]),
            },
        ];
        let input = NativePortableVolumeInput::new_channels(
            frame.clone(),
            [2, 2, 2],
            PortableScalarType::Uint16,
            channels.clone(),
        )
        .unwrap();
        assert_eq!(input.channels, channels);
        assert!(matches!(
            NativePortableVolumeInput::new_channels(
                frame,
                [2, 2, 2],
                PortableScalarType::Uint16,
                vec![
                    PortableVolumeChannel {
                        page_offset: 1,
                        page_count: 1,
                        transfer: transfer([255, 0, 0]),
                    },
                    PortableVolumeChannel {
                        page_offset: 0,
                        page_count: 1,
                        transfer: transfer([0, 255, 0]),
                    },
                ],
            ),
            Err(LayerRenderError::PortableDirectVolumeRequiresOnePage)
        ));
    }

    #[test]
    fn direct_portable_volume_admits_ordered_multi_page_words_only() {
        let transfer = PortableChannelTransfer {
            color_srgb: [255, 255, 255],
            window_start: 0.0,
            window_end: 3.0,
            opacity: 1.0,
            inverted: false,
        };
        let descriptor = NativeLayerDescriptor {
            layer_id: LayerId(4),
            page_offset: 0,
            page_count: 2,
            transform: LayerTransform::IDENTITY,
        };
        let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
        let pages = PortablePageSubmission::from_uploads([
            PortablePageUpload {
                page: 0,
                words: vec![1; page_words],
            },
            PortablePageUpload {
                page: 1,
                words: vec![3],
            },
        ])
        .unwrap();
        let frame = NativePortableFrameInput::new(vec![descriptor.clone()], pages).unwrap();
        let input = NativePortableVolumeInput::new(
            frame,
            [page_words as u32 + 1, 1, 1],
            PortableScalarType::Uint16,
            transfer,
        )
        .unwrap();
        assert_eq!(input.frame.page_submission.pages[0].len(), page_words);
        assert_eq!(input.frame.page_submission.pages[1], vec![3]);

        let trailing = PortablePageSubmission::from_uploads([
            PortablePageUpload {
                page: 0,
                words: vec![1; page_words],
            },
            PortablePageUpload {
                page: 1,
                words: vec![3],
            },
            PortablePageUpload {
                page: 2,
                words: vec![4],
            },
        ])
        .unwrap();
        let frame = NativePortableFrameInput::new(vec![descriptor], trailing).unwrap();
        assert!(matches!(
            NativePortableVolumeInput::new(
                frame,
                [page_words as u32 + 1, 1, 1],
                PortableScalarType::Uint16,
                transfer
            ),
            Err(LayerRenderError::PortableVolumeWordCount { .. })
        ));
    }

    fn request(generation: u64) -> RenderRequest {
        RenderRequest {
            generation: RenderGeneration(generation),
            target: RenderTarget::new(
                PhysicalExtent::new(2_880, 1_800).unwrap(),
                ColorFormat::Rgba16Float,
                ColorEncoding::Linear,
                DepthAttachment::RayDistanceF32,
            )
            .unwrap(),
        }
    }

    #[test]
    fn target_contract_is_physical_linear_and_depth_aware() {
        let frame = FrameDescriptor {
            generation: RenderGeneration(3),
            target: request(3).target,
            progress: FrameProgress::Refining { pass: 2 },
        };

        assert_eq!(
            frame.target.extent,
            PhysicalExtent::new(2_880, 1_800).unwrap()
        );
        assert_eq!(frame.target.depth, DepthAttachment::RayDistanceF32);
        assert!(RenderTarget::new(
            frame.target.extent,
            ColorFormat::Rgba16Float,
            ColorEncoding::Srgb,
            DepthAttachment::None,
        )
        .is_err());
    }

    #[test]
    fn admission_keeps_only_the_latest_queued_camera_request() {
        let mut admission = RenderAdmission::default();
        assert_eq!(admission.submit(request(1)), Admission::Start(request(1)));
        assert_eq!(
            admission.submit(request(2)),
            Admission::Queued { replaced: None }
        );
        assert_eq!(
            admission.submit(request(3)),
            Admission::Queued {
                replaced: Some(RenderGeneration(2))
            }
        );

        assert_eq!(admission.complete(RenderGeneration(1)), Some(request(3)));
        assert_eq!(admission.in_flight(), Some(request(3)));
        assert_eq!(admission.complete(RenderGeneration(2)), None);
        assert_eq!(admission.complete(RenderGeneration(3)), None);
    }

    fn brick(timepoint: u32, channel: u32, level: u32, xyz: [u32; 3]) -> BrickKey {
        BrickKey {
            timepoint,
            channel,
            level,
            xyz,
        }
    }

    #[test]
    fn portable_pool_packs_static_page_locations_and_keeps_full_cache_keys() {
        let mut pool = BrickPool::with_slot_words(2, 2, 8).unwrap();
        let a = brick(0, 0, 1, [0, 0, 0]);
        let b = brick(1, 0, 1, [0, 0, 0]);
        let c = brick(0, 1, 1, [0, 0, 0]);

        assert_eq!(pool.capacity(), 4);
        assert_eq!(pool.words_per_slot(), 8);
        assert_eq!(
            pool.reside(a).unwrap(),
            BrickResidency::Loaded {
                location: BrickLocation::new(0, 0),
                evicted: None,
            }
        );
        assert_eq!(
            pool.reside(b).unwrap(),
            BrickResidency::Loaded {
                location: BrickLocation::new(0, 8),
                evicted: None,
            }
        );
        assert_eq!(
            pool.reside(c).unwrap(),
            BrickResidency::Loaded {
                location: BrickLocation::new(1, 0),
                evicted: None,
            }
        );
        assert_ne!(pool.resident_location(a), pool.resident_location(b));
        assert_eq!(pool.resident_location(b).unwrap().offset_words(), 8);
        assert_eq!(pool.resident_location(c).unwrap().packed(), 1 << 20);
    }

    #[test]
    fn lru_eviction_preserves_a_pinned_coarse_fallback() {
        let mut pool = BrickPool::new(1, 3).unwrap();
        let coarse = brick(0, 0, 4, [0, 0, 0]);
        let old = brick(0, 0, 0, [0, 0, 0]);
        let recent = brick(0, 0, 0, [1, 0, 0]);
        let incoming = brick(0, 0, 0, [2, 0, 0]);

        pool.reside_pinned(coarse).unwrap();
        pool.reside(old).unwrap();
        pool.reside(recent).unwrap();
        pool.touch(recent);
        assert_eq!(
            pool.reside(incoming).unwrap(),
            BrickResidency::Loaded {
                location: BrickLocation::new(0, 1),
                evicted: Some(old),
            }
        );
        assert!(pool.resident_location(coarse).is_some());
        assert!(pool.is_pinned(coarse));
        assert!(pool.resident_location(old).is_none());
        assert!(pool.resident_location(recent).is_some());
    }

    #[test]
    fn pool_rejects_nonportable_shapes_and_all_pinned_eviction() {
        assert!(matches!(
            BrickPool::new(0, 1),
            Err(BrickPoolError::InvalidPageCount(0))
        ));
        assert!(matches!(
            BrickPool::new(5, 1),
            Err(BrickPoolError::InvalidPageCount(5))
        ));
        assert!(matches!(
            BrickPool::new(1, 0),
            Err(BrickPoolError::InvalidSlotsPerPage(0))
        ));
        assert!(matches!(
            BrickPool::with_slot_words(1, 1, 0),
            Err(BrickPoolError::InvalidWordsPerSlot(0))
        ));
        assert!(matches!(
            BrickPool::with_slot_words(1, 2, BrickLocation::OFFSET_MASK),
            Err(BrickPoolError::SlotFootprintDoesNotFitPortableLocation { .. })
        ));

        let mut pool = BrickPool::new(1, 1).unwrap();
        pool.reside_pinned(brick(0, 0, 4, [0, 0, 0])).unwrap();
        assert_eq!(
            pool.reside(brick(0, 0, 0, [0, 0, 0])),
            Err(BrickPoolError::AllSlotsPinned)
        );
    }

    #[test]
    fn portable_annotation_projection_preserves_style_and_per_vertex_depth() {
        struct TestProjector;
        impl AnnotationProjector for TestProjector {
            fn project(&self, position: PhysicalVec3) -> Option<ProjectedAnnotationVertex> {
                Some(ProjectedAnnotationVertex {
                    pixel: [position[0] as f32, position[1] as f32],
                    ray_distance: position[2] as f32,
                })
            }

            fn project_radius(&self, _: PhysicalVec3, radius: f32) -> Option<f32> {
                Some(radius * 2.0)
            }
        }
        let overlay = AnnotationOverlay {
            annotation_id: AnnotationId(9),
            primitives: vec![
                OverlayPrimitive::Segment {
                    start: [1.0, 2.0, 3.0],
                    end: [4.0, 5.0, 6.0],
                    radius: 0.25,
                    color_srgb: [7, 8, 9],
                },
                OverlayPrimitive::Triangle {
                    vertices: [[2.0, 3.0, 1.0], [5.0, 3.0, 2.0], [3.0, 7.0, 4.0]],
                    color_srgb: [10, 11, 12],
                },
            ],
        };
        let projected = project_annotation_overlays(
            &[overlay],
            PhysicalExtent::new(16, 16).unwrap(),
            &TestProjector,
        )
        .unwrap();
        assert_eq!(projected.len(), 2);
        assert_eq!(projected[0].kind, PortableAnnotationPrimitiveKind::Segment);
        assert_eq!(projected[0].color_srgb, [7, 8, 9]);
        assert_eq!(projected[0].radius, 0.5);
        assert_eq!(projected[0].vertices[1].ray_distance, 6.0);
        assert_eq!(projected[1].kind, PortableAnnotationPrimitiveKind::Triangle);
        assert_eq!(projected[1].vertices[2].pixel, [3.0, 7.0]);
        assert_eq!(projected[1].vertices[2].ray_distance, 4.0);
        assert_eq!(
            projected[0].words()[..4],
            [2, 10, 0x0007_0809, 0.5_f32.to_bits()]
        );
    }

    #[test]
    fn portable_annotation_projection_rejects_invalid_camera_output_and_ids() {
        struct BadProjector;
        impl AnnotationProjector for BadProjector {
            fn project(&self, _: PhysicalVec3) -> Option<ProjectedAnnotationVertex> {
                Some(ProjectedAnnotationVertex {
                    pixel: [32.0, 0.0],
                    ray_distance: -1.0,
                })
            }

            fn project_radius(&self, _: PhysicalVec3, radius: f32) -> Option<f32> {
                Some(radius)
            }
        }
        let overlay = AnnotationOverlay {
            annotation_id: AnnotationId(1),
            primitives: vec![OverlayPrimitive::Point {
                center: [0.0; 3],
                radius: 1.0,
                color_srgb: [0; 3],
            }],
        };
        assert!(matches!(
            project_annotation_overlays(
                std::slice::from_ref(&overlay),
                PhysicalExtent::new(16, 16).unwrap(),
                &BadProjector
            ),
            Err(AnnotationProjectionError::NegativeRayDistance(-1.0))
        ));
        let oversized = AnnotationOverlay {
            annotation_id: AnnotationId(u64::from(u32::MAX) + 1),
            primitives: Vec::new(),
        };
        assert!(matches!(
            project_annotation_overlays(
                &[oversized],
                PhysicalExtent::new(16, 16).unwrap(),
                &BadProjector
            ),
            Err(AnnotationProjectionError::InvalidAnnotationId(_))
        ));

        struct OffscreenProjector;
        impl AnnotationProjector for OffscreenProjector {
            fn project(&self, _: PhysicalVec3) -> Option<ProjectedAnnotationVertex> {
                Some(ProjectedAnnotationVertex {
                    pixel: [-4.0, 32.0],
                    ray_distance: 2.0,
                })
            }

            fn project_radius(&self, _: PhysicalVec3, radius: f32) -> Option<f32> {
                Some(radius)
            }
        }
        assert_eq!(
            project_annotation_overlays(
                &[overlay],
                PhysicalExtent::new(16, 16).unwrap(),
                &OffscreenProjector
            )
            .unwrap()[0]
                .vertices[0]
                .pixel,
            [-4.0, 32.0]
        );
    }

    #[test]
    fn physical_annotation_geometry_expands_without_voxel_assumptions() {
        let style = OverlayStyle::new(1.5, 0.25).unwrap();
        let point = Annotation::new(
            AnnotationId(1),
            "cell",
            AnnotationGeometry::Point([1.0, 2.0, 30.0]),
            [10, 20, 30],
        )
        .unwrap();
        assert_eq!(
            annotation_overlay(&point, style).primitives,
            vec![OverlayPrimitive::Point {
                center: [1.0, 2.0, 30.0],
                radius: 1.5,
                color_srgb: [10, 20, 30],
            }]
        );

        let polygon = Annotation::new(
            AnnotationId(2),
            "roi",
            AnnotationGeometry::Polygon(vec![[0.0, 0.0, 4.0], [2.0, 0.0, 4.0], [2.0, 1.0, 4.0]]),
            [255, 0, 0],
        )
        .unwrap();
        assert_eq!(
            annotation_overlay(&polygon, style).primitives,
            vec![
                OverlayPrimitive::Segment {
                    start: [0.0, 0.0, 4.0],
                    end: [2.0, 0.0, 4.0],
                    radius: 0.25,
                    color_srgb: [255, 0, 0],
                },
                OverlayPrimitive::Segment {
                    start: [2.0, 0.0, 4.0],
                    end: [2.0, 1.0, 4.0],
                    radius: 0.25,
                    color_srgb: [255, 0, 0],
                },
                OverlayPrimitive::Segment {
                    start: [2.0, 1.0, 4.0],
                    end: [0.0, 0.0, 4.0],
                    radius: 0.25,
                    color_srgb: [255, 0, 0],
                },
                OverlayPrimitive::Triangle {
                    vertices: [[0.0, 0.0, 4.0], [2.0, 0.0, 4.0], [2.0, 1.0, 4.0]],
                    color_srgb: [255, 0, 0],
                },
            ]
        );
    }

    #[test]
    fn annotation_ray_picker_uses_depth_distance_and_stable_ids() {
        let ray = PickRay::new([0.0, 0.0, 0.0], [0.0, 0.0, 2.0]).unwrap();
        let style = OverlayStyle::new(0.5, 0.25).unwrap();
        let far = Annotation::new(
            AnnotationId(9),
            "far",
            AnnotationGeometry::Point([0.0, 0.0, 8.0]),
            [1, 2, 3],
        )
        .unwrap();
        let near = Annotation::new(
            AnnotationId(4),
            "near",
            AnnotationGeometry::Polyline(vec![[-1.0, 0.0, 3.0], [1.0, 0.0, 3.0]]),
            [4, 5, 6],
        )
        .unwrap();
        let overlays = vec![
            annotation_overlay(&far, style),
            annotation_overlay(&near, style),
        ];
        assert_eq!(
            pick_annotation_overlays(&overlays, ray, f64::INFINITY),
            Ok(Some(AnnotationPick {
                annotation_id: AnnotationId(4),
                distance: 3.0,
            }))
        );
        assert_eq!(pick_annotation_overlays(&overlays, ray, 2.5), Ok(None));
        assert_eq!(
            pick_annotation_overlays_at_depth(&overlays, ray, RayDistance::no_hit()),
            pick_annotation_overlays(&overlays, ray, f64::INFINITY),
        );
        assert_eq!(
            pick_annotation_overlays_at_depth(&overlays, ray, RayDistance::new(2.5).unwrap()),
            Ok(None),
        );
        assert!(RayDistance::no_hit().is_no_hit());
        assert!(!RayDistance::new(2.5).unwrap().is_no_hit());
        assert!(RayDistance::new(f32::NAN).is_err());
        assert!(RayDistance::new(f32::NEG_INFINITY).is_err());
        assert!(RayDistance::new(-0.1).is_err());
        let equal = vec![
            AnnotationOverlay {
                annotation_id: AnnotationId(7),
                primitives: vec![OverlayPrimitive::Point {
                    center: [0.0, 0.0, 5.0],
                    radius: 1.0,
                    color_srgb: [0; 3],
                }],
            },
            AnnotationOverlay {
                annotation_id: AnnotationId(2),
                primitives: vec![OverlayPrimitive::Point {
                    center: [0.0, 0.0, 5.0],
                    radius: 1.0,
                    color_srgb: [0; 3],
                }],
            },
        ];
        assert_eq!(
            pick_annotation_overlays(&equal, ray, f64::INFINITY)
                .unwrap()
                .unwrap()
                .annotation_id,
            AnnotationId(2)
        );
        assert!(PickRay::new([0.0; 3], [0.0; 3]).is_err());
        assert!(pick_annotation_overlays(&equal, ray, -1.0).is_err());
    }

    #[test]
    fn coplanar_concave_polygons_tessellate_but_nonplanar_polygons_remain_outline_only() {
        let style = OverlayStyle::new(1.0, 0.25).unwrap();
        let concave = Annotation::new(
            AnnotationId(4),
            "concave roi",
            AnnotationGeometry::Polygon(vec![
                [0.0, 0.0, 2.0],
                [3.0, 0.0, 2.0],
                [3.0, 3.0, 2.0],
                [1.5, 1.0, 2.0],
                [0.0, 3.0, 2.0],
            ]),
            [3, 4, 5],
        )
        .unwrap();
        let concave_overlay = annotation_overlay(&concave, style);
        assert_eq!(
            concave_overlay
                .primitives
                .iter()
                .filter(|primitive| matches!(primitive, OverlayPrimitive::Triangle { .. }))
                .count(),
            3
        );

        let nonplanar = Annotation::new(
            AnnotationId(5),
            "slanted roi",
            AnnotationGeometry::Polygon(vec![
                [0.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [2.0, 2.0, 1.0],
                [0.0, 2.0, 0.0],
            ]),
            [3, 4, 5],
        )
        .unwrap();
        let nonplanar_overlay = annotation_overlay(&nonplanar, style);
        assert_eq!(nonplanar_overlay.primitives.len(), 4);
        assert!(nonplanar_overlay
            .primitives
            .iter()
            .all(|primitive| !matches!(primitive, OverlayPrimitive::Triangle { .. })));

        let self_intersecting = Annotation::new(
            AnnotationId(6),
            "bow tie roi",
            AnnotationGeometry::Polygon(vec![
                [0.0, 0.0, 2.0],
                [2.0, 2.0, 2.0],
                [0.0, 2.0, 2.0],
                [2.0, 0.0, 2.0],
            ]),
            [3, 4, 5],
        )
        .unwrap();
        assert!(annotation_overlay(&self_intersecting, style)
            .primitives
            .iter()
            .all(|primitive| !matches!(primitive, OverlayPrimitive::Triangle { .. })));
    }

    #[test]
    fn rectangle_and_ellipse_rois_expand_in_physical_space() {
        let style = OverlayStyle::new(1.0, 0.25).unwrap();
        let rectangle = Annotation::new(
            AnnotationId(10),
            "oblique rectangle",
            AnnotationGeometry::Rectangle {
                center: [10.0, 20.0, 30.0],
                half_axes: [[2.0, 0.0, 1.0], [0.0, 3.0, 2.0]],
            },
            [1, 2, 3],
        )
        .unwrap();
        let rectangle = annotation_overlay(&rectangle, style);
        assert_eq!(rectangle.primitives.len(), 6);
        assert!(matches!(
            rectangle.primitives[0],
            OverlayPrimitive::Segment {
                start: [8.0, 17.0, 27.0],
                end: [12.0, 17.0, 29.0],
                ..
            }
        ));
        assert_eq!(
            rectangle
                .primitives
                .iter()
                .filter(|primitive| matches!(primitive, OverlayPrimitive::Triangle { .. }))
                .count(),
            2
        );

        let ellipse = Annotation::new(
            AnnotationId(11),
            "oblique ellipse",
            AnnotationGeometry::Ellipse {
                center: [10.0, 20.0, 30.0],
                radii: [[2.0, 0.0, 1.0], [0.0, 3.0, 2.0]],
            },
            [1, 2, 3],
        )
        .unwrap();
        let ellipse = annotation_overlay(&ellipse, style);
        assert_eq!(ellipse.primitives.len(), 62);
        assert!(matches!(
            ellipse.primitives[0],
            OverlayPrimitive::Segment {
                start: [12.0, 20.0, 31.0],
                ..
            }
        ));
        assert_eq!(
            ellipse
                .primitives
                .iter()
                .filter(|primitive| matches!(primitive, OverlayPrimitive::Triangle { .. }))
                .count(),
            30
        );
    }

    #[test]
    fn invisible_annotations_do_not_emit_geometry_and_style_is_validated() {
        let mut annotation = Annotation::new(
            AnnotationId(3),
            "hidden line",
            AnnotationGeometry::Polyline(vec![[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]]),
            [1, 2, 3],
        )
        .unwrap();
        annotation.visible = false;
        assert!(
            annotation_overlay(&annotation, OverlayStyle::new(1.0, 1.0).unwrap())
                .primitives
                .is_empty()
        );
        assert!(matches!(
            OverlayStyle::new(0.0, 1.0),
            Err(OverlayError::InvalidPointRadius(0.0))
        ));
        assert!(matches!(
            OverlayStyle::new(1.0, f32::NAN),
            Err(OverlayError::InvalidLineRadius(value)) if value.is_nan()
        ));
    }

    #[test]
    fn additive_channels_apply_window_opacity_and_linear_srgb_colour() {
        let red = ChannelState::new(
            true,
            [255, 0, 0],
            newvolim_scene::ChannelWindow::new(10.0, 20.0).unwrap(),
            0.5,
        )
        .unwrap();
        let disabled = ChannelState::new(
            false,
            [0, 255, 0],
            newvolim_scene::ChannelWindow::new(0.0, 1.0).unwrap(),
            1.0,
        )
        .unwrap();
        let rgba = composite_additive_channels(&[(red, 15.0), (disabled, 1.0)]);
        assert_eq!(rgba, [0.25, 0.0, 0.0, 0.25]);
        assert_eq!(
            composite_additive_channels(&[(
                ChannelState::new(
                    true,
                    [255, 255, 255],
                    newvolim_scene::ChannelWindow::new(4.0, 4.0).unwrap(),
                    1.0,
                )
                .unwrap(),
                3.0,
            )]),
            [0.0; 4]
        );
        let saturated = composite_additive_channels(&[
            (
                ChannelState::new(
                    true,
                    [255, 0, 0],
                    newvolim_scene::ChannelWindow::new(0.0, 1.0).unwrap(),
                    0.75,
                )
                .unwrap(),
                1.0,
            ),
            (
                ChannelState::new(
                    true,
                    [0, 255, 0],
                    newvolim_scene::ChannelWindow::new(0.0, 1.0).unwrap(),
                    0.75,
                )
                .unwrap(),
                1.0,
            ),
        ]);
        assert_eq!(saturated, [0.75, 0.75, 0.0, 1.0]);
    }

    #[test]
    fn ordered_layers_draw_later_linear_premultiplied_content_over_earlier_layers() {
        let red = ChannelState::new(
            true,
            [255, 0, 0],
            newvolim_scene::ChannelWindow::new(0.0, 1.0).unwrap(),
            0.5,
        )
        .unwrap();
        let green = ChannelState::new(
            true,
            [0, 255, 0],
            newvolim_scene::ChannelWindow::new(0.0, 1.0).unwrap(),
            0.5,
        )
        .unwrap();
        assert_eq!(
            composite_ordered_layers(&[
                (std::slice::from_ref(&red), &[1.0]),
                (std::slice::from_ref(&green), &[1.0]),
            ])
            .unwrap(),
            [0.25, 0.5, 0.0, 0.75]
        );
        assert!(matches!(
            composite_ordered_layers(&[(std::slice::from_ref(&red), &[])]),
            Err(LayerCompositeError::ChannelSampleCount { layer_index: 0, .. })
        ));
    }

    fn channel(enabled: bool, color_srgb: [u8; 3]) -> ChannelState {
        ChannelState::new(
            enabled,
            color_srgb,
            newvolim_scene::ChannelWindow::new(0.0, 100.0).unwrap(),
            0.75,
        )
        .unwrap()
    }

    #[test]
    fn layer_render_plan_preserves_image_order_transform_and_source_channel_indices() {
        use newvolim_scene::{LabelPalette, Layer, LayerId, LayerTransform, Scene};

        let first_transform = LayerTransform::new([0.5, 0.5, 3.0], [1.0, 2.0, 3.0]).unwrap();
        let mut scene = Scene::default();
        scene
            .insert_layer(Layer::image(
                LayerId(7),
                "first",
                first_transform,
                vec![channel(true, [255, 0, 0]), channel(false, [0, 255, 0])],
            ))
            .unwrap();
        scene
            .insert_layer(Layer::labels(
                LayerId(8),
                "segmentation",
                LayerTransform::IDENTITY,
                LabelPalette::default(),
            ))
            .unwrap();
        let mut hidden = Layer::image(
            LayerId(9),
            "hidden",
            LayerTransform::IDENTITY,
            vec![channel(true, [0, 0, 255])],
        );
        hidden.visible = false;
        scene.insert_layer(hidden).unwrap();
        scene
            .insert_layer(Layer::image(
                LayerId(10),
                "second",
                LayerTransform::IDENTITY,
                vec![
                    channel(false, [255, 255, 255]),
                    channel(true, [3, 4, 5]),
                    channel(true, [6, 7, 8]),
                ],
            ))
            .unwrap();

        let plan = LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(2, 2)).unwrap();
        assert_eq!(plan.image_layers.len(), 2);
        assert_eq!(plan.image_layers[0].layer_id, LayerId(7));
        assert_eq!(plan.image_layers[0].transform, first_transform);
        assert_eq!(plan.image_layers[0].channels[0].source_index, 0);
        assert_eq!(plan.image_layers[1].layer_id, LayerId(10));
        assert_eq!(
            plan.image_layers[1]
                .channels
                .iter()
                .map(|channel| channel.source_index)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn layer_render_plan_is_empty_when_every_channel_of_the_only_layer_is_disabled() {
        use newvolim_scene::{Layer, LayerId, LayerTransform, Scene};

        let mut scene = Scene::default();
        scene
            .insert_layer(Layer::image(
                LayerId(1),
                "all-off",
                LayerTransform::IDENTITY,
                vec![channel(false, [255, 0, 0]), channel(false, [0, 255, 0])],
            ))
            .unwrap();
        let plan = LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(4, 4)).unwrap();
        assert!(plan.image_layers.is_empty());
        assert!(native_layer_descriptors(&plan).unwrap().is_empty());
    }

    #[test]
    fn layer_render_plan_rejects_capacity_overflow_without_dropping_scene_content() {
        use newvolim_scene::{Layer, LayerId, LayerTransform, Scene};

        let mut scene = Scene::default();
        scene
            .insert_layer(Layer::image(
                LayerId(1),
                "a",
                LayerTransform::IDENTITY,
                vec![channel(true, [1, 2, 3]), channel(true, [4, 5, 6])],
            ))
            .unwrap();
        assert_eq!(
            LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(1, 1)),
            Err(LayerRenderError::TooManyChannels {
                layer_id: LayerId(1),
                requested: 2,
                capacity: 1,
            })
        );

        scene
            .insert_layer(Layer::image(
                LayerId(2),
                "b",
                LayerTransform::IDENTITY,
                vec![channel(true, [7, 8, 9])],
            ))
            .unwrap();
        assert_eq!(
            LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(1, 2)),
            Err(LayerRenderError::TooManyImageLayers {
                requested: 2,
                capacity: 1,
            })
        );
        assert!(matches!(
            LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(0, 2)),
            Err(LayerRenderError::ZeroImageLayerCapacity)
        ));
        assert!(matches!(
            LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(2, 0)),
            Err(LayerRenderError::ZeroChannelCapacity)
        ));
    }

    #[test]
    fn native_descriptors_allocate_static_pages_in_scene_order() {
        use newvolim_scene::{Layer, LayerId, LayerTransform, Scene};
        let mut scene = Scene::default();
        for (id, count) in [(1, 1), (2, 2)] {
            scene
                .insert_layer(Layer::image(
                    LayerId(id),
                    "layer",
                    LayerTransform::IDENTITY,
                    (0..count).map(|_| channel(true, [1, 2, 3])).collect(),
                ))
                .unwrap();
        }
        let descriptors = native_layer_descriptors(
            &LayerRenderPlan::from_scene(&scene, LayerRenderLimits::new(4, 4)).unwrap(),
        )
        .unwrap();
        assert_eq!(descriptors[0].page_offset, 0);
        assert_eq!(descriptors[1].page_offset, 1);
        assert_eq!(descriptors[1].page_count, 2);
    }
    #[test]
    fn curved_mesh_faces_and_holes_have_two_sided_depth_limited_picking() {
        let vertices = vec![[0., 0., 2.], [2., 0., 2.], [0., 2., 2.], [2., 2., 3.]];
        let mesh = Annotation::new(
            AnnotationId(90),
            "curved",
            AnnotationGeometry::TriangleMesh {
                vertices: vertices.clone(),
                triangles: vec![[0, 1, 2], [1, 3, 2]],
                wireframe: false,
            },
            [20, 200, 30],
        )
        .unwrap();
        let style = OverlayStyle::new(0.01, 0.01).unwrap();
        let overlay = annotation_overlay(&mesh, style);
        assert_eq!(overlay.primitives.len(), 2);
        for ray in [
            PickRay::new([0.5, 0.5, 0.], [0., 0., 1.]).unwrap(),
            PickRay::new([0.5, 0.5, 4.], [0., 0., -1.]).unwrap(),
        ] {
            assert!(
                pick_annotation_overlays(std::slice::from_ref(&overlay), ray, 3.)
                    .unwrap()
                    .is_some()
            );
            assert!(
                pick_annotation_overlays(std::slice::from_ref(&overlay), ray, 1.)
                    .unwrap()
                    .is_none()
            );
        }
        let hole = Annotation::new(
            AnnotationId(91),
            "hole",
            AnnotationGeometry::TriangleMesh {
                vertices,
                triangles: vec![[0, 1, 2]],
                wireframe: false,
            },
            [20, 200, 30],
        )
        .unwrap();
        let ray = PickRay::new([1.5, 1.5, 0.], [0., 0., 1.]).unwrap();
        assert!(
            pick_annotation_overlays(&[annotation_overlay(&hole, style)], ray, 10.)
                .unwrap()
                .is_none()
        );
        let mut wire = mesh.clone();
        if let AnnotationGeometry::TriangleMesh { wireframe, .. } = &mut wire.geometry {
            *wireframe = true;
        }
        let wire = annotation_overlay(&wire, style);
        assert_eq!(wire.primitives.len(), 5); // shared edge emitted once
        assert!(wire
            .primitives
            .iter()
            .all(|p| matches!(p, OverlayPrimitive::Segment { .. })));
    }
}
