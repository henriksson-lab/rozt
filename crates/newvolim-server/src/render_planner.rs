//! Typed, semantics-preserving selection for server volume renderers.
//!
//! Executors are intentionally absent from this module. They receive one admitted plan and may
//! fail, but must not silently pick another backend with weaker capabilities. The route owner can
//! try the next *admitted* plan while retaining the rejection diagnostics for every other backend.

use std::fmt;

pub use newvolim_render::{
    CompositionDepthMode, CompositionEntry, CompositionError, CompositionOwner as OverlayOwner,
    CompositionPlan, CompositionSemantic, ExecutedComposition,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderBackend {
    EmptyScene,
    PalaceNativeScene,
    PortableDemandScene,
    PortableStaticScene,
    PortableWgpuScene,
}

impl RenderBackend {
    pub const fn name(self) -> &'static str {
        match self {
            Self::EmptyScene => "empty-scene",
            Self::PalaceNativeScene => "palace-native-scene",
            Self::PortableDemandScene => "portable-demand-scene",
            Self::PortableStaticScene => "portable-static-scene",
            Self::PortableWgpuScene => "portable-wgpu-scene",
        }
    }

    pub const fn capabilities(self) -> BackendCapabilities {
        match self {
            Self::EmptyScene => BackendCapabilities {
                max_image_layers: Some(0),
                max_enabled_channels: Some(0),
                preserves_layer_transforms: true,
                preserves_overlays: true,
                supports_progressive_quality: false,
            },
            Self::PalaceNativeScene => BackendCapabilities {
                max_image_layers: None,
                max_enabled_channels: Some(4),
                preserves_layer_transforms: true,
                preserves_overlays: true,
                supports_progressive_quality: true,
            },
            Self::PortableDemandScene | Self::PortableStaticScene | Self::PortableWgpuScene => {
                BackendCapabilities {
                    max_image_layers: None,
                    max_enabled_channels: None,
                    preserves_layer_transforms: true,
                    preserves_overlays: true,
                    supports_progressive_quality: false,
                }
            }
        }
    }
}

/// The semantic capabilities used for planning. Store- and packet-specific limits are narrower
/// executor admission checks; they may reject a plan, but never broaden these guarantees.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackendCapabilities {
    pub max_image_layers: Option<usize>,
    pub max_enabled_channels: Option<usize>,
    pub preserves_layer_transforms: bool,
    pub preserves_overlays: bool,
    /// Whether this backend can return a useful preview before its final-quality result.
    /// A final-only backend still satisfies an interactive request; the reverse is not true.
    pub supports_progressive_quality: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RenderIntent {
    pub visible_image_layers: usize,
    pub enabled_channels: usize,
    pub transformed_layers: bool,
    pub projected_annotations: bool,
    pub world_annotations: bool,
    pub marker_points: bool,
    pub marker_segments: bool,
    pub mask_volumes: bool,
    pub wants_depth: bool,
}

/// Compatibility name at the call site while the larger server request already uses the public
/// protocol's `VolumeRenderIntent` for interactive/settled/final quality. Together those two
/// typed values are the complete render intent; neither is inferred again by a fallback.
pub type RenderSemantics = RenderIntent;

impl RenderIntent {
    pub fn overlay_free(self) -> bool {
        !self.projected_annotations
            && !self.world_annotations
            && !self.marker_points
            && !self.marker_segments
            && !self.mask_volumes
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayPlan {
    pub projected_annotations: OverlayOwner,
    pub world_annotations: OverlayOwner,
    pub marker_points: OverlayOwner,
    pub marker_segments: OverlayOwner,
    pub mask_volumes: OverlayOwner,
}

impl OverlayPlan {
    fn portable(semantics: RenderSemantics) -> Self {
        let final_if = |present| {
            if present {
                OverlayOwner::FinalCompositor
            } else {
                OverlayOwner::None
            }
        };
        Self {
            projected_annotations: final_if(semantics.projected_annotations),
            // Demand rendering can consume world geometry as ray events. The route reports its
            // actual renderer and the final compositor owns it for all other portable routes.
            world_annotations: final_if(semantics.world_annotations),
            marker_points: final_if(semantics.marker_points),
            marker_segments: final_if(semantics.marker_segments),
            mask_volumes: final_if(semantics.mask_volumes),
        }
    }
}

fn composition_plan(overlays: OverlayPlan) -> CompositionPlan {
    CompositionPlan::new([
        CompositionEntry {
            semantic: CompositionSemantic::ProjectedAnnotations,
            owner: overlays.projected_annotations,
            depth_mode: CompositionDepthMode::Projected,
        },
        CompositionEntry {
            semantic: CompositionSemantic::WorldAnnotations,
            owner: overlays.world_annotations,
            depth_mode: CompositionDepthMode::DepthTested,
        },
        CompositionEntry {
            semantic: CompositionSemantic::MarkerPoints,
            owner: overlays.marker_points,
            depth_mode: CompositionDepthMode::DepthTested,
        },
        CompositionEntry {
            semantic: CompositionSemantic::MarkerSegments,
            owner: overlays.marker_segments,
            depth_mode: CompositionDepthMode::DepthTested,
        },
        CompositionEntry {
            semantic: CompositionSemantic::MaskVolumes,
            owner: overlays.mask_volumes,
            depth_mode: CompositionDepthMode::IntegratedVolume,
        },
    ])
    .expect("one entry is declared for each scientific composition semantic")
}

/// Bind semantic intent to the concrete backend proof returned by an admitted executor. The
/// backend is fixed at this point; every semantic it did not consume is assigned to the single
/// final compositor before that compositor runs.
pub fn composition_plan_after_backend(
    semantics: RenderSemantics,
    backend: &ExecutedComposition,
) -> CompositionPlan {
    let mut entries = Vec::new();
    let mut add = |present, semantic, depth_mode| {
        if present {
            entries.push(CompositionEntry {
                semantic,
                owner: if backend.is_consumed(semantic) {
                    OverlayOwner::Backend
                } else {
                    OverlayOwner::FinalCompositor
                },
                depth_mode,
            });
        }
    };
    add(
        semantics.projected_annotations,
        CompositionSemantic::ProjectedAnnotations,
        CompositionDepthMode::Projected,
    );
    add(
        semantics.world_annotations,
        CompositionSemantic::WorldAnnotations,
        CompositionDepthMode::DepthTested,
    );
    add(
        semantics.marker_points,
        CompositionSemantic::MarkerPoints,
        CompositionDepthMode::DepthTested,
    );
    add(
        semantics.marker_segments,
        CompositionSemantic::MarkerSegments,
        CompositionDepthMode::DepthTested,
    );
    add(
        semantics.mask_volumes,
        CompositionSemantic::MaskVolumes,
        CompositionDepthMode::IntegratedVolume,
    );
    CompositionPlan::new(entries)
        .expect("render intent declares every composition semantic at most once")
}

/// Record one successful final-compositor pass and prove that every admitted semantic now has
/// exactly one owner. Call only after the compositor has returned its attachments successfully.
pub fn finish_composition(
    plan: &CompositionPlan,
    executed: &mut ExecutedComposition,
) -> Result<(), CompositionError> {
    for entry in plan.entries() {
        if entry.owner == OverlayOwner::FinalCompositor {
            executed.consumed(entry.semantic, entry.owner);
        }
    }
    plan.verify(executed)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderPlan {
    pub backend: RenderBackend,
    /// Copied verbatim so an executor cannot reconstruct a weaker request from its own defaults.
    /// Interactive/settled/final cadence remains the protocol `VolumeRenderIntent` carried by
    /// the enclosing server request.
    pub intent: RenderIntent,
    pub overlays: OverlayPlan,
    pub composition: CompositionPlan,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendRejection {
    pub backend: RenderBackend,
    pub reasons: Vec<&'static str>,
}

impl fmt::Display for BackendRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} rejected: {}",
            self.backend.name(),
            self.reasons.join(", ")
        )
    }
}

pub fn admit(
    backend: RenderBackend,
    semantics: RenderSemantics,
) -> Result<RenderPlan, BackendRejection> {
    let mut reasons = Vec::new();
    let capabilities = backend.capabilities();
    if capabilities
        .max_image_layers
        .is_some_and(|maximum| semantics.visible_image_layers > maximum)
    {
        reasons.push("too many visible image layers");
    }
    if capabilities
        .max_enabled_channels
        .is_some_and(|maximum| semantics.enabled_channels > maximum)
    {
        reasons.push("too many enabled channels");
    }
    if semantics.transformed_layers && !capabilities.preserves_layer_transforms {
        reasons.push("cannot preserve layer transforms");
    }
    if !semantics.overlay_free() && !capabilities.preserves_overlays {
        reasons.push("cannot preserve scene overlays");
    }
    match backend {
        RenderBackend::EmptyScene => {
            if semantics.visible_image_layers != 0 {
                reasons.push("empty renderer requires no visible image layer");
            }
        }
        RenderBackend::PalaceNativeScene => {
            if semantics.visible_image_layers == 0 {
                reasons.push("no visible image layer");
            }
            // Detailed scalar-source/placement admission remains in LocalSession. This planner
            // states the semantic upper bound; the executor-specific adapter narrows it further.
        }
        RenderBackend::PortableDemandScene
        | RenderBackend::PortableStaticScene
        | RenderBackend::PortableWgpuScene => {
            if semantics.visible_image_layers == 0 {
                reasons.push("no visible image layer");
            }
        }
    }
    if !reasons.is_empty() {
        return Err(BackendRejection { backend, reasons });
    }
    let overlays = match backend {
        RenderBackend::EmptyScene
        | RenderBackend::PortableDemandScene
        | RenderBackend::PortableStaticScene
        | RenderBackend::PortableWgpuScene => OverlayPlan::portable(semantics),
        RenderBackend::PalaceNativeScene => OverlayPlan {
            projected_annotations: if semantics.projected_annotations {
                OverlayOwner::Backend
            } else {
                OverlayOwner::None
            },
            world_annotations: if semantics.world_annotations {
                OverlayOwner::Backend
            } else {
                OverlayOwner::None
            },
            // Native admission may move masks/points to the backend after validating their exact
            // representation. Until then the final compositor owns them.
            marker_points: if semantics.marker_points {
                OverlayOwner::FinalCompositor
            } else {
                OverlayOwner::None
            },
            marker_segments: if semantics.marker_segments {
                OverlayOwner::FinalCompositor
            } else {
                OverlayOwner::None
            },
            mask_volumes: if semantics.mask_volumes {
                OverlayOwner::FinalCompositor
            } else {
                OverlayOwner::None
            },
        },
    };
    let composition = composition_plan(overlays);
    Ok(RenderPlan {
        backend,
        intent: semantics,
        overlays,
        composition,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_plan_assigns_every_present_overlay_once() {
        let plan = admit(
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
        )
        .unwrap();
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
        let plan = admit(
            RenderBackend::PortableDemandScene,
            RenderSemantics {
                visible_image_layers: 1,
                enabled_channels: 1,
                marker_points: true,
                ..Default::default()
            },
        )
        .unwrap();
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
        let plan = composition_plan_after_backend(semantics, &executed);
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
            admit(RenderBackend::PortableDemandScene, semantics).unwrap(),
            admit(RenderBackend::PortableStaticScene, semantics).unwrap(),
            admit(RenderBackend::PortableWgpuScene, semantics).unwrap(),
        ];
        assert_eq!(plans[0].backend, RenderBackend::PortableDemandScene);
        assert_eq!(plans[1].backend, RenderBackend::PortableStaticScene);
        assert_eq!(plans[2].backend, RenderBackend::PortableWgpuScene);
        assert_ne!(plans[0].backend, plans[1].backend);
    }
}
