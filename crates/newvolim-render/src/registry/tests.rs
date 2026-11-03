// rust-refactor: test-only
use super::*;
use crate::planner::BACKEND_ORDER;

#[test]
fn renderer_registry_is_ordered_unique_and_dispatch_complete() {
    let registry = RendererRegistry::builtin();
    let expected = BACKEND_ORDER
        .into_iter()
        .filter(|backend| match backend {
            RenderBackend::EmptyScene => cfg!(feature = "renderer-empty"),
            RenderBackend::PalaceNativeScene => cfg!(feature = "renderer-palace"),
            RenderBackend::PortableDemandScene => cfg!(feature = "renderer-demand"),
            RenderBackend::PortableStaticScene => cfg!(feature = "renderer-static"),
            RenderBackend::PortableWgpuScene => cfg!(feature = "renderer-wgpu"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        registry
            .descriptors()
            .iter()
            .map(|descriptor| descriptor.backend)
            .collect::<Vec<_>>(),
        expected
    );
    for descriptor in registry.descriptors() {
        assert_eq!(registry.by_id(descriptor.id).unwrap(), descriptor);
        assert_eq!(registry.by_backend(descriptor.backend).unwrap(), descriptor);
    }
}

#[test]
fn builtin_host_extensions_reuse_one_immutable_descriptor_allocation() {
    let first = RenderExtensions::builtin();
    let second = RenderExtensions::builtin();
    assert!(std::ptr::eq(first, second));
    assert_eq!(
        first.renderers().descriptors().as_ptr(),
        second.renderers().descriptors().as_ptr()
    );
    assert_eq!(
        first.overlays().descriptors().as_ptr(),
        second.overlays().descriptors().as_ptr()
    );
}

#[test]
fn planning_uses_the_overlay_registry_from_the_same_host_extension_set() {
    let renderers =
        RendererRegistry::new([RendererDescriptor::for_backend(RenderBackend::EmptyScene)])
            .unwrap();
    let missing = RenderExtensions::new(renderers.clone(), OverlayRegistry::new([]).unwrap());
    let intent = RenderIntent {
        projected_annotations: true,
        ..RenderIntent::default()
    };
    let rejected = crate::planner::plan_with_extensions(
        intent,
        crate::planner::RenderEnvironment::ALL,
        &missing,
    );
    assert!(rejected.attempts.is_empty());
    assert_eq!(
        rejected.unavailable_overlays,
        [CompositionSemantic::ProjectedAnnotations]
    );

    let custom_projected = OverlayDescriptor {
        id: OverlayPluginId::new("example.overlay.custom-projected"),
        ..BUILTIN_OVERLAYS[0]
    };
    let installed =
        RenderExtensions::new(renderers, OverlayRegistry::new([custom_projected]).unwrap());
    let admitted = crate::planner::plan_with_extensions(
        intent,
        crate::planner::RenderEnvironment::ALL,
        &installed,
    );
    let attempt = admitted
        .attempt(RenderBackend::EmptyScene)
        .expect("the same installed overlay descriptor admits the renderer");
    assert_eq!(
        attempt.composition.entries(),
        &[CompositionEntry {
            semantic: CompositionSemantic::ProjectedAnnotations,
            owner: CompositionOwner::FinalCompositor,
            depth_mode: CompositionDepthMode::Projected,
        }]
    );
    assert_eq!(
        installed
            .overlays()
            .by_semantic(CompositionSemantic::ProjectedAnnotations)
            .unwrap()
            .id,
        custom_projected.id
    );
}

#[test]
fn renderer_lookup_does_not_fallback_and_duplicates_are_rejected() {
    let only_empty =
        RendererRegistry::new([RendererDescriptor::for_backend(RenderBackend::EmptyScene)])
            .unwrap();
    assert_eq!(
        only_empty.by_backend(RenderBackend::PalaceNativeScene),
        Err(RenderRegistryError::BackendNotInstalled(
            RenderBackend::PalaceNativeScene
        ))
    );
    assert!(matches!(
        RendererRegistry::new([
            RendererDescriptor::for_backend(RenderBackend::EmptyScene),
            RendererDescriptor::for_backend(RenderBackend::EmptyScene),
        ]),
        Err(RenderRegistryError::DuplicateRendererId(_))
    ));
    let mismatched = RendererDescriptor {
        execution: RendererExecution::PortableWgpu,
        ..RendererDescriptor::for_backend(RenderBackend::PortableStaticScene)
    };
    assert_eq!(
        RendererRegistry::new([mismatched]),
        Err(RenderRegistryError::ExecutionBackendMismatch(mismatched.id))
    );

    let intent = crate::planner::RenderIntent {
        visible_image_layers: 1,
        enabled_channels: 1,
        ..crate::planner::RenderIntent::default()
    };
    let extensions = RenderExtensions::new(only_empty, OverlayRegistry::builtin());
    let plan = crate::planner::plan_with_extensions(
        intent,
        crate::planner::RenderEnvironment::ALL,
        &extensions,
    );
    assert!(plan.attempts.is_empty());
    assert_eq!(plan.rejections.len(), 1);
    assert_eq!(plan.rejections[0].backend, RenderBackend::EmptyScene);
}

#[test]
fn overlay_registry_has_one_dispatch_entry_per_composition_semantic() {
    let registry = OverlayRegistry::builtin();
    let expected = BUILTIN_OVERLAYS
        .into_iter()
        .filter(|descriptor| match descriptor.semantic {
            CompositionSemantic::ProjectedAnnotations => cfg!(feature = "overlay-projected"),
            CompositionSemantic::WorldAnnotations => cfg!(feature = "overlay-world"),
            CompositionSemantic::MarkerPoints | CompositionSemantic::MarkerSegments => {
                cfg!(feature = "overlay-markers")
            }
            CompositionSemantic::MaskVolumes => cfg!(feature = "overlay-masks"),
        })
        .count();
    assert_eq!(registry.descriptors().len(), expected);
    for descriptor in registry.descriptors() {
        assert_eq!(registry.by_id(descriptor.id).unwrap(), descriptor);
        assert_eq!(
            registry.by_semantic(descriptor.semantic).unwrap(),
            descriptor
        );
    }
    assert!(BUILTIN_OVERLAYS[0].accepts_primitives(AnnotationPrimitiveCapabilities::ALL));
    assert!(BUILTIN_OVERLAYS[2].accepts_primitives(AnnotationPrimitiveCapabilities::POINTS));
    assert!(!BUILTIN_OVERLAYS[2].accepts_primitives(AnnotationPrimitiveCapabilities::SEGMENTS));
    assert!(BUILTIN_OVERLAYS[4].accepts_primitives(AnnotationPrimitiveCapabilities::NONE));
    assert!(!BUILTIN_OVERLAYS[4].accepts_primitives(AnnotationPrimitiveCapabilities::POINTS));
    let duplicate = OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.duplicate-world"),
        ..BUILTIN_OVERLAYS[1]
    };
    assert_eq!(
        OverlayRegistry::new([BUILTIN_OVERLAYS[1], duplicate]),
        Err(RenderRegistryError::DuplicateOverlaySemantic(
            CompositionSemantic::WorldAnnotations
        ))
    );
    let mismatched = OverlayDescriptor {
        loader: OverlayLoaderAdapter::MarkerPoints,
        ..BUILTIN_OVERLAYS[1]
    };
    assert_eq!(
        OverlayRegistry::new([mismatched]),
        Err(RenderRegistryError::OverlayLoaderSemanticMismatch(
            mismatched.id
        ))
    );

    let projected_only = OverlayRegistry::new([BUILTIN_OVERLAYS[0]]).unwrap();
    let intent = RenderIntent {
        projected_annotations: true,
        marker_points: true,
        ..Default::default()
    };
    assert_eq!(
        projected_only.discovery_for(intent),
        Err(vec![CompositionSemantic::MarkerPoints])
    );
    assert_eq!(
        projected_only.composition_entries(|_| CompositionOwner::FinalCompositor),
        vec![CompositionEntry {
            semantic: CompositionSemantic::ProjectedAnnotations,
            owner: CompositionOwner::FinalCompositor,
            depth_mode: CompositionDepthMode::Projected,
        }]
    );
}

#[test]
fn overlay_registry_owns_typed_heterogeneous_loader_dispatch() {
    #[derive(Default)]
    struct Context(Vec<OverlayDiscovery>);

    impl OverlayLoadContext for Context {
        type Payload = OverlayDiscovery;
        type Error = &'static str;

        fn load_projected_annotations(&mut self) -> Result<Self::Payload, Self::Error> {
            self.0.push(OverlayDiscovery::ProjectedAnnotations);
            Ok(OverlayDiscovery::ProjectedAnnotations)
        }

        fn load_world_annotations(&mut self) -> Result<Self::Payload, Self::Error> {
            self.0.push(OverlayDiscovery::WorldAnnotations);
            Ok(OverlayDiscovery::WorldAnnotations)
        }

        fn load_marker_points(&mut self) -> Result<Self::Payload, Self::Error> {
            self.0.push(OverlayDiscovery::MarkerPoints);
            Ok(OverlayDiscovery::MarkerPoints)
        }

        fn load_marker_segments(&mut self) -> Result<Self::Payload, Self::Error> {
            self.0.push(OverlayDiscovery::MarkerSegments);
            Ok(OverlayDiscovery::MarkerSegments)
        }

        fn load_mask_volumes(&mut self) -> Result<Self::Payload, Self::Error> {
            self.0.push(OverlayDiscovery::MaskVolumes);
            Ok(OverlayDiscovery::MaskVolumes)
        }
    }

    let custom_marker_points = OverlayDescriptor {
        id: OverlayPluginId::new("example.overlay.custom-points"),
        ..BUILTIN_OVERLAYS[2]
    };
    let registry = OverlayRegistry::new([
        BUILTIN_OVERLAYS[0],
        custom_marker_points,
        BUILTIN_OVERLAYS[4],
    ])
    .unwrap();
    let intent = RenderIntent {
        projected_annotations: true,
        marker_points: true,
        mask_volumes: true,
        ..Default::default()
    };
    let mut context = Context::default();
    let loaded = registry.load_requested(intent, &mut context).unwrap();
    assert_eq!(
        loaded
            .iter()
            .map(|(_, payload)| *payload)
            .collect::<Vec<_>>(),
        vec![
            OverlayDiscovery::ProjectedAnnotations,
            OverlayDiscovery::MarkerPoints,
            OverlayDiscovery::MaskVolumes,
        ]
    );
    assert_eq!(
        context.0,
        loaded
            .iter()
            .map(|(_, payload)| *payload)
            .collect::<Vec<_>>()
    );
    assert!(loaded
        .iter()
        .any(|(plugin, payload)| *plugin == custom_marker_points.id
            && *payload == OverlayDiscovery::MarkerPoints));
}

#[cfg(all(feature = "renderer-demand", feature = "overlay-markers"))]
#[test]
fn execution_receipt_is_exact_and_rejects_backend_substitution() {
    let registry = RendererRegistry::builtin();
    let plan = crate::planner::plan(crate::planner::RenderIntent {
        visible_image_layers: 1,
        enabled_channels: 1,
        marker_points: true,
        ..Default::default()
    });
    let attempt = plan
        .attempt(RenderBackend::PortableDemandScene)
        .expect("demand renderer is installed and admitted");
    let mut consumed = crate::ExecutedComposition::default();
    consumed.consumed(
        CompositionSemantic::MarkerPoints,
        crate::CompositionOwner::Backend,
    );
    let receipt = attempt
        .executed_receipt(
            &registry,
            RenderBackend::PortableDemandScene,
            consumed.clone(),
        )
        .unwrap();
    assert_eq!(receipt.backend, RenderBackend::PortableDemandScene);
    assert_eq!(
        receipt.renderer_id,
        registry.by_backend(receipt.backend).unwrap().id
    );
    assert!(matches!(
        attempt.executed_receipt(&registry, RenderBackend::PortableWgpuScene, consumed),
        Err(crate::planner::ExecutionReceiptError::BackendMismatch { .. })
    ));
}

#[cfg(not(feature = "overlay-masks"))]
#[test]
fn missing_overlay_capability_rejects_every_renderer_without_semantic_fallback() {
    let plan = crate::planner::plan(crate::planner::RenderIntent {
        visible_image_layers: 1,
        enabled_channels: 1,
        mask_volumes: true,
        ..Default::default()
    });
    assert!(plan.attempts.is_empty());
    assert_eq!(
        plan.unavailable_overlays,
        [CompositionSemantic::MaskVolumes]
    );
}
