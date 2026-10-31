//! Shared render-planning authority lives in `newvolim-render`.

pub use newvolim_render::planner::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(backend: RenderBackend, semantics: RenderSemantics) -> PlannedRender {
        plan(semantics)
            .attempt(backend)
            .expect("test backend is admitted")
            .clone()
    }

    #[test]
    fn portable_plan_assigns_every_present_overlay_once() {
        let plan = attempt(
            RenderBackend::PortableDemandScene,
            RenderSemantics {
                visible_image_layers: 1,
                enabled_channels: 1,
                projected_annotations: true,
                world_annotations: true,
                marker_points: true,
                marker_segments: true,
                mask_volumes: true,
                ..Default::default()
            },
        );
        assert_eq!(
            plan.overlays.projected_annotations,
            OverlayOwner::FinalCompositor
        );
        assert_eq!(
            plan.overlays.world_annotations,
            OverlayOwner::FinalCompositor
        );
        assert_eq!(plan.overlays.marker_points, OverlayOwner::FinalCompositor);
        assert_eq!(plan.overlays.marker_segments, OverlayOwner::FinalCompositor);
        assert_eq!(plan.overlays.mask_volumes, OverlayOwner::FinalCompositor);

        let mut executed = ExecutedComposition::default();
        for entry in plan.composition.entries() {
            executed.consumed(entry.semantic, entry.owner);
        }
        assert_eq!(plan.composition.verify(&executed), Ok(()));
    }

    #[test]
    fn composition_proof_rejects_missing_duplicate_and_wrong_owner() {
        let plan = attempt(
            RenderBackend::PortableDemandScene,
            RenderSemantics {
                visible_image_layers: 1,
                enabled_channels: 1,
                marker_points: true,
                ..Default::default()
            },
        );
        assert_eq!(
            plan.composition.verify(&ExecutedComposition::default()),
            Err(CompositionError::Missing(CompositionSemantic::MarkerPoints))
        );

        let mut wrong = ExecutedComposition::default();
        wrong.consumed(CompositionSemantic::MarkerPoints, OverlayOwner::Backend);
        assert!(matches!(
            plan.composition.verify(&wrong),
            Err(CompositionError::WrongOwner { .. })
        ));

        let mut duplicate = ExecutedComposition::default();
        duplicate.consumed(
            CompositionSemantic::MarkerPoints,
            OverlayOwner::FinalCompositor,
        );
        duplicate.consumed(
            CompositionSemantic::MarkerPoints,
            OverlayOwner::FinalCompositor,
        );
        assert_eq!(
            plan.composition.verify(&duplicate),
            Err(CompositionError::ConsumedMultipleTimes(
                CompositionSemantic::MarkerPoints
            ))
        );
    }

    #[test]
    fn concrete_backend_proof_assigns_only_the_remainder_to_final_compositor() {
        let semantics = RenderSemantics {
            visible_image_layers: 1,
            enabled_channels: 1,
            marker_points: true,
            marker_segments: true,
            ..Default::default()
        };
        let mut executed = ExecutedComposition::default();
        executed.consumed(CompositionSemantic::MarkerPoints, OverlayOwner::Backend);
        let admitted = attempt(RenderBackend::PortableDemandScene, semantics);
        let plan = admitted.composition_for(&executed);
        assert_eq!(
            plan.entries()
                .iter()
                .find(|entry| entry.semantic == CompositionSemantic::MarkerPoints)
                .map(|entry| entry.owner),
            Some(OverlayOwner::Backend)
        );
        assert_eq!(
            plan.entries()
                .iter()
                .find(|entry| entry.semantic == CompositionSemantic::MarkerSegments)
                .map(|entry| entry.owner),
            Some(OverlayOwner::FinalCompositor)
        );
        assert_eq!(finish_composition(&plan, &mut executed), Ok(()));
    }

    #[test]
    fn portable_backend_identity_is_concrete_before_execution() {
        let semantics = RenderSemantics {
            visible_image_layers: 1,
            enabled_channels: 1,
            ..Default::default()
        };
        let plans = [
            attempt(RenderBackend::PortableDemandScene, semantics),
            attempt(RenderBackend::PortableStaticScene, semantics),
            attempt(RenderBackend::PortableWgpuScene, semantics),
        ];
        assert_eq!(plans[0].backend, RenderBackend::PortableDemandScene);
        assert_eq!(plans[1].backend, RenderBackend::PortableStaticScene);
        assert_eq!(plans[2].backend, RenderBackend::PortableWgpuScene);
        assert_ne!(plans[0].backend, plans[1].backend);
    }
}
