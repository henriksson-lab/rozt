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

pub(crate) mod backend;
pub use backend::BackendCapabilities;
pub use backend::OverlayIntent;
pub use backend::RenderBackend;
pub use backend::RenderEnvironment;
pub use backend::RenderIntent;
pub use backend::RenderSemantics;
pub use backend::BACKEND_ORDER;

/// The camera-invariant image-layer facts needed by renderer policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ImageLayerSemantics {
    pub visible_image_layers: usize,
    pub enabled_channels: usize,
    pub transformed_layers: bool,
}

/// Scene owners compute one coherent snapshot. Keeping this as one method prevents a caller from
/// traversing or materializing the same layer collection once per scalar fact.
pub trait RenderScene {
    fn image_layer_semantics(&self) -> ImageLayerSemantics;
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

    fn owner(self, semantic: CompositionSemantic) -> OverlayOwner {
        match semantic {
            CompositionSemantic::ProjectedAnnotations => self.projected_annotations,
            CompositionSemantic::WorldAnnotations => self.world_annotations,
            CompositionSemantic::MarkerPoints => self.marker_points,
            CompositionSemantic::MarkerSegments => self.marker_segments,
            CompositionSemantic::MaskVolumes => self.mask_volumes,
        }
    }
}

fn composition_plan(overlays: OverlayPlan, registry: &crate::OverlayRegistry) -> CompositionPlan {
    CompositionPlan::new(registry.composition_entries(|semantic| overlays.owner(semantic)))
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

/// Typed proof returned by an executor for one exact admitted attempt. Construction rejects an
/// uninstalled backend, unexpected semantic, or duplicate consumption; it never substitutes the
/// next renderer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutedRenderReceipt {
    pub backend: RenderBackend,
    pub renderer_id: crate::RendererId,
    pub consumed: ExecutedComposition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionReceiptError {
    RendererUnavailable(RenderBackend),
    BackendMismatch {
        planned: RenderBackend,
        actual: RenderBackend,
    },
    UnexpectedSemantic(CompositionSemantic),
    DuplicateSemantic(CompositionSemantic),
    WrongOwner(CompositionSemantic),
}

impl PlannedRender {
    pub fn executed_receipt(
        &self,
        registry: &crate::RendererRegistry,
        actual_backend: RenderBackend,
        consumed: ExecutedComposition,
    ) -> Result<ExecutedRenderReceipt, ExecutionReceiptError> {
        if actual_backend != self.backend {
            return Err(ExecutionReceiptError::BackendMismatch {
                planned: self.backend,
                actual: actual_backend,
            });
        }
        let descriptor = registry
            .by_backend(actual_backend)
            .map_err(|_| ExecutionReceiptError::RendererUnavailable(actual_backend))?;
        for semantic in consumed.semantics() {
            if !self
                .composition
                .entries()
                .iter()
                .any(|entry| entry.semantic == semantic)
            {
                return Err(ExecutionReceiptError::UnexpectedSemantic(semantic));
            }
            let owners = consumed.consumers(semantic);
            if owners.len() != 1 {
                return Err(ExecutionReceiptError::DuplicateSemantic(semantic));
            }
            if owners[0] != OverlayOwner::Backend {
                return Err(ExecutionReceiptError::WrongOwner(semantic));
            }
        }
        Ok(ExecutedRenderReceipt {
            backend: actual_backend,
            renderer_id: descriptor.id,
            consumed,
        })
    }
}

/// One renderer-core decision for the complete fallback chain. Executors may reject an admitted
/// attempt for device/store-specific reasons, but may only advance to the next attempt declared
/// here. They never invent their own backend order or weaker semantics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderPlan {
    pub intent: RenderIntent,
    pub attempts: Vec<PlannedRender>,
    pub rejections: Vec<BackendRejection>,
    pub unavailable_overlays: Vec<CompositionSemantic>,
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
    overlays_registry: &crate::OverlayRegistry,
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
    let composition = composition_plan(overlays, overlays_registry);
    Ok(PlannedRender {
        backend,
        intent: semantics,
        overlays,
        composition,
    })
}

/// Construct scientific intent and the entire ordered fallback chain in one authority.
pub fn plan_scene(scene: &impl RenderScene, overlays: OverlayIntent) -> RenderPlan {
    plan_scene_in_environment(scene, overlays, RenderEnvironment::ALL)
}

pub fn plan_scene_in_environment(
    scene: &impl RenderScene,
    overlays: OverlayIntent,
    environment: RenderEnvironment,
) -> RenderPlan {
    let image = scene.image_layer_semantics();
    plan_in_environment(
        RenderIntent {
            visible_image_layers: image.visible_image_layers,
            enabled_channels: image.enabled_channels,
            transformed_layers: image.transformed_layers,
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
    plan_with_extensions(intent, environment, crate::RenderExtensions::builtin())
}

/// Host-extension-explicit planner entry point. Only descriptors installed in this exact host
/// composition are considered. Renderer admission, overlay availability and final composition
/// therefore cannot consult different registries.
pub fn plan_with_extensions(
    intent: RenderIntent,
    environment: RenderEnvironment,
    extensions: &crate::RenderExtensions,
) -> RenderPlan {
    let mut attempts = Vec::new();
    let mut rejections = Vec::new();
    let unavailable_overlays = extensions
        .overlays()
        .discovery_for(intent)
        .err()
        .unwrap_or_default();
    for descriptor in extensions.renderers().descriptors() {
        let backend = descriptor.backend;
        if !unavailable_overlays.is_empty() {
            rejections.push(BackendRejection {
                backend,
                reasons: vec!["required overlay capability is unavailable"],
            });
            continue;
        }
        if backend == RenderBackend::PalaceNativeScene && !environment.palace_native_available {
            rejections.push(BackendRejection {
                backend,
                reasons: vec!["native runtime unavailable"],
            });
            continue;
        }
        match admit(backend, intent, extensions.overlays()) {
            Ok(attempt) => attempts.push(attempt),
            Err(rejection) => rejections.push(rejection),
        }
    }
    RenderPlan {
        intent,
        attempts,
        rejections,
        unavailable_overlays,
    }
}

#[cfg(all(
    test,
    feature = "renderer-empty",
    feature = "renderer-palace",
    feature = "renderer-demand",
    feature = "renderer-static",
    feature = "renderer-wgpu",
    feature = "overlay-projected",
    feature = "overlay-world",
    feature = "overlay-markers",
    feature = "overlay-masks"
))]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Scene {
        layers: usize,
        channels: usize,
        transformed: bool,
    }

    impl RenderScene for Scene {
        fn image_layer_semantics(&self) -> ImageLayerSemantics {
            ImageLayerSemantics {
                visible_image_layers: self.layers,
                enabled_channels: self.channels,
                transformed_layers: self.transformed,
            }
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
    fn planner_reads_one_coherent_image_layer_snapshot() {
        struct CountedScene(Cell<usize>);
        impl RenderScene for CountedScene {
            fn image_layer_semantics(&self) -> ImageLayerSemantics {
                self.0.set(self.0.get() + 1);
                ImageLayerSemantics {
                    visible_image_layers: 1,
                    enabled_channels: 2,
                    transformed_layers: false,
                }
            }
        }

        let scene = CountedScene(Cell::new(0));
        let plan = plan_scene(&scene, OverlayIntent::default());
        assert_eq!(scene.0.get(), 1);
        assert_eq!(plan.intent.visible_image_layers, 1);
        assert_eq!(plan.intent.enabled_channels, 2);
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
