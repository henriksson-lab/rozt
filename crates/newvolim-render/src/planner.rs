//! Typed, semantics-preserving selection for server volume renderers.
//!
//! Executors are intentionally absent from this module. They receive one admitted plan and may
//! fail, but must not silently pick another backend with weaker capabilities. The route owner can
//! try the next *admitted* plan while retaining the rejection diagnostics for every other backend.

use std::fmt;

pub use crate::{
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

/// The image-layer facts needed by the renderer policy.  Scene owners implement this once; route
/// and transport layers never reconstruct renderer semantics from their own view of the scene.
pub trait RenderScene {
    fn visible_image_layers(&self) -> usize;
    fn enabled_channels(&self) -> usize;
    fn has_transformed_layers(&self) -> bool;
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OverlayIntent {
    pub projected_annotations: bool,
    pub world_annotations: bool,
    pub marker_points: bool,
    pub marker_segments: bool,
    pub mask_volumes: bool,
    pub wants_depth: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenderEnvironment {
    pub palace_native_available: bool,
}

impl RenderEnvironment {
    pub const ALL: Self = Self {
        palace_native_available: true,
    };
    pub const PORTABLE_ONLY: Self = Self {
        palace_native_available: false,
    };
}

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
pub struct PlannedRender {
    pub backend: RenderBackend,
    /// Copied verbatim so an executor cannot reconstruct a weaker request from its own defaults.
    /// Interactive/settled/final cadence remains the protocol `VolumeRenderIntent` carried by
    /// the enclosing server request.
    pub intent: RenderIntent,
    pub overlays: OverlayPlan,
    pub composition: CompositionPlan,
}

/// One renderer-core decision for the complete fallback chain. Executors may reject an admitted
/// attempt for device/store-specific reasons, but may only advance to the next attempt declared
/// here. They never invent their own backend order or weaker semantics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderPlan {
    pub intent: RenderIntent,
    pub attempts: Vec<PlannedRender>,
    pub rejections: Vec<BackendRejection>,
}

impl RenderPlan {
    pub fn attempt(&self, backend: RenderBackend) -> Option<&PlannedRender> {
        self.attempts.iter().find(|plan| plan.backend == backend)
    }

    pub fn portable_attempts(&self) -> impl Iterator<Item = &PlannedRender> {
        self.attempts.iter().filter(|plan| {
            matches!(
                plan.backend,
                RenderBackend::PortableDemandScene
                    | RenderBackend::PortableStaticScene
                    | RenderBackend::PortableWgpuScene
            )
        })
    }
}

impl PlannedRender {
    pub fn composition_for(&self, receipt: &ExecutedComposition) -> CompositionPlan {
        CompositionPlan::new(
            self.composition
                .entries()
                .iter()
                .map(|entry| CompositionEntry {
                    semantic: entry.semantic,
                    owner: if receipt.is_consumed(entry.semantic) {
                        OverlayOwner::Backend
                    } else {
                        OverlayOwner::FinalCompositor
                    },
                    depth_mode: entry.depth_mode,
                }),
        )
        .expect("an admitted render plan contains each semantic exactly once")
    }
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

fn admit(
    backend: RenderBackend,
    semantics: RenderSemantics,
) -> Result<PlannedRender, BackendRejection> {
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
    Ok(PlannedRender {
        backend,
        intent: semantics,
        overlays,
        composition,
    })
}

pub const BACKEND_ORDER: [RenderBackend; 5] = [
    RenderBackend::EmptyScene,
    RenderBackend::PalaceNativeScene,
    RenderBackend::PortableDemandScene,
    RenderBackend::PortableStaticScene,
    RenderBackend::PortableWgpuScene,
];

/// Construct scientific intent and the entire ordered fallback chain in one authority.
pub fn plan_scene(scene: &impl RenderScene, overlays: OverlayIntent) -> RenderPlan {
    plan_scene_in_environment(scene, overlays, RenderEnvironment::ALL)
}

pub fn plan_scene_in_environment(
    scene: &impl RenderScene,
    overlays: OverlayIntent,
    environment: RenderEnvironment,
) -> RenderPlan {
    plan_in_environment(
        RenderIntent {
            visible_image_layers: scene.visible_image_layers(),
            enabled_channels: scene.enabled_channels(),
            transformed_layers: scene.has_transformed_layers(),
            projected_annotations: overlays.projected_annotations,
            world_annotations: overlays.world_annotations,
            marker_points: overlays.marker_points,
            marker_segments: overlays.marker_segments,
            mask_volumes: overlays.mask_volumes,
            wants_depth: overlays.wants_depth,
        },
        environment,
    )
}

/// Admit the canonical backend order for already constructed semantics.
pub fn plan(intent: RenderIntent) -> RenderPlan {
    plan_in_environment(intent, RenderEnvironment::ALL)
}

pub fn plan_in_environment(intent: RenderIntent, environment: RenderEnvironment) -> RenderPlan {
    let mut attempts = Vec::new();
    let mut rejections = Vec::new();
    for backend in BACKEND_ORDER {
        if backend == RenderBackend::PalaceNativeScene && !environment.palace_native_available {
            rejections.push(BackendRejection {
                backend,
                reasons: vec!["native runtime unavailable"],
            });
            continue;
        }
        match admit(backend, intent) {
            Ok(attempt) => attempts.push(attempt),
            Err(rejection) => rejections.push(rejection),
        }
    }
    RenderPlan {
        intent,
        attempts,
        rejections,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scene {
        layers: usize,
        channels: usize,
        transformed: bool,
    }

    impl RenderScene for Scene {
        fn visible_image_layers(&self) -> usize {
            self.layers
        }
        fn enabled_channels(&self) -> usize {
            self.channels
        }
        fn has_transformed_layers(&self) -> bool {
            self.transformed
        }
    }

    #[test]
    fn renderer_core_owns_complete_backend_order() {
        let plan = plan_scene(
            &Scene {
                layers: 1,
                channels: 1,
                transformed: false,
            },
            OverlayIntent::default(),
        );
        assert_eq!(
            plan.attempts
                .iter()
                .map(|attempt| attempt.backend)
                .collect::<Vec<_>>(),
            vec![
                RenderBackend::PalaceNativeScene,
                RenderBackend::PortableDemandScene,
                RenderBackend::PortableStaticScene,
                RenderBackend::PortableWgpuScene,
            ]
        );
        assert_eq!(plan.rejections[0].backend, RenderBackend::EmptyScene);
    }

    #[test]
    fn empty_scene_has_no_fallback_invented_by_executor() {
        let plan = plan_scene(
            &Scene {
                layers: 0,
                channels: 0,
                transformed: false,
            },
            OverlayIntent::default(),
        );
        assert_eq!(plan.attempts.len(), 1);
        assert_eq!(plan.attempts[0].backend, RenderBackend::EmptyScene);
    }
}
