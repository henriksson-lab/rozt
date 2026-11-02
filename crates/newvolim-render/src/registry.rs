use std::{collections::BTreeSet, fmt};

use crate::{
    planner::{BackendCapabilities, RenderBackend, RenderIntent, BACKEND_ORDER},
    CompositionDepthMode, CompositionEntry, CompositionOwner, CompositionSemantic,
};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RendererId(&'static str);

impl RendererId {
    pub const fn new(value: &'static str) -> Self {
        Self(value)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityVersion {
    pub major: u16,
    pub minor: u16,
}

impl CapabilityVersion {
    pub const V1: Self = Self { major: 1, minor: 0 };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RendererDescriptor {
    pub id: RendererId,
    pub version: CapabilityVersion,
    pub backend: RenderBackend,
    pub capabilities: BackendCapabilities,
    pub execution: RendererExecution,
}

/// Stable executor contract selected by the registry. Portable/server adapters match this typed
/// value, never backend names or a second route-local preference list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RendererExecution {
    Empty,
    PalaceNative,
    PortableDemand,
    PortableStatic,
    PortableWgpu,
}

impl RendererExecution {
    pub const fn backend(self) -> RenderBackend {
        match self {
            Self::Empty => RenderBackend::EmptyScene,
            Self::PalaceNative => RenderBackend::PalaceNativeScene,
            Self::PortableDemand => RenderBackend::PortableDemandScene,
            Self::PortableStatic => RenderBackend::PortableStaticScene,
            Self::PortableWgpu => RenderBackend::PortableWgpuScene,
        }
    }
}

impl RendererDescriptor {
    pub const fn for_backend(backend: RenderBackend) -> Self {
        Self {
            id: RendererId::new(backend.name()),
            version: CapabilityVersion::V1,
            backend,
            capabilities: backend.capabilities(),
            execution: match backend {
                RenderBackend::EmptyScene => RendererExecution::Empty,
                RenderBackend::PalaceNativeScene => RendererExecution::PalaceNative,
                RenderBackend::PortableDemandScene => RendererExecution::PortableDemand,
                RenderBackend::PortableStaticScene => RendererExecution::PortableStatic,
                RenderBackend::PortableWgpuScene => RendererExecution::PortableWgpu,
            },
        }
    }
}

/// Ordered renderer catalogue. Registration order is the explicit planner order; lookups never
/// substitute another renderer. A caller that wants fallback must iterate descriptors itself and
/// record each admission failure, as the planner does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RendererRegistry {
    descriptors: Vec<RendererDescriptor>,
}

impl RendererRegistry {
    pub fn new(
        descriptors: impl IntoIterator<Item = RendererDescriptor>,
    ) -> Result<Self, RenderRegistryError> {
        let descriptors: Vec<_> = descriptors.into_iter().collect();
        let mut ids = BTreeSet::new();
        let mut backends = BTreeSet::new();
        for descriptor in &descriptors {
            if descriptor.id.as_str().is_empty() {
                return Err(RenderRegistryError::EmptyRendererId);
            }
            if !ids.insert(descriptor.id) {
                return Err(RenderRegistryError::DuplicateRendererId(descriptor.id));
            }
            if !backends.insert(descriptor.backend) {
                return Err(RenderRegistryError::DuplicateBackend(descriptor.backend));
            }
            if descriptor.capabilities != descriptor.backend.capabilities() {
                return Err(RenderRegistryError::CapabilityMismatch(descriptor.id));
            }
            if descriptor.execution.backend() != descriptor.backend {
                return Err(RenderRegistryError::ExecutionBackendMismatch(descriptor.id));
            }
        }
        Ok(Self { descriptors })
    }

    pub fn builtin() -> Self {
        let mut descriptors = Vec::new();
        for backend in BACKEND_ORDER {
            let enabled = match backend {
                RenderBackend::EmptyScene => cfg!(feature = "renderer-empty"),
                RenderBackend::PalaceNativeScene => cfg!(feature = "renderer-palace"),
                RenderBackend::PortableDemandScene => cfg!(feature = "renderer-demand"),
                RenderBackend::PortableStaticScene => cfg!(feature = "renderer-static"),
                RenderBackend::PortableWgpuScene => cfg!(feature = "renderer-wgpu"),
            };
            if enabled {
                descriptors.push(RendererDescriptor::for_backend(backend));
            }
        }
        Self::new(descriptors)
            .expect("built-in renderer IDs, backends, and capabilities are unique")
    }

    pub fn descriptors(&self) -> &[RendererDescriptor] {
        &self.descriptors
    }

    pub fn by_id(&self, id: RendererId) -> Result<&RendererDescriptor, RenderRegistryError> {
        self.descriptors
            .iter()
            .find(|descriptor| descriptor.id == id)
            .ok_or(RenderRegistryError::RendererNotInstalled(id))
    }

    pub fn by_backend(
        &self,
        backend: RenderBackend,
    ) -> Result<&RendererDescriptor, RenderRegistryError> {
        self.descriptors
            .iter()
            .find(|descriptor| descriptor.backend == backend)
            .ok_or(RenderRegistryError::BackendNotInstalled(backend))
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OverlayPluginId(&'static str);

impl OverlayPluginId {
    pub const fn new(value: &'static str) -> Self {
        Self(value)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayDescriptor {
    pub id: OverlayPluginId,
    pub version: CapabilityVersion,
    pub semantic: CompositionSemantic,
    pub depth_mode: CompositionDepthMode,
    pub loader: OverlayLoaderAdapter,
}

/// Renderer-neutral discovery lane. It identifies the typed data contract without owning server
/// catalogue traversal or loading, which remains in the dataset services.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlayDiscovery {
    ProjectedAnnotations,
    WorldAnnotations,
    MarkerPoints,
    MarkerSegments,
    MaskVolumes,
}

/// Typed adapter owned by an overlay registry entry. The registry remains independent of the
/// server's concrete payloads: an adapter supplies one associated payload enum and implements the
/// five strongly typed loading operations. This keeps heterogeneous loading type-safe without an
/// `Any` service locator or a second switch in each caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlayLoaderAdapter {
    ProjectedAnnotations,
    WorldAnnotations,
    MarkerPoints,
    MarkerSegments,
    MaskVolumes,
}

pub trait OverlayLoadContext {
    type Payload;
    type Error;

    fn load_projected_annotations(&mut self) -> Result<Self::Payload, Self::Error>;
    fn load_world_annotations(&mut self) -> Result<Self::Payload, Self::Error>;
    fn load_marker_points(&mut self) -> Result<Self::Payload, Self::Error>;
    fn load_marker_segments(&mut self) -> Result<Self::Payload, Self::Error>;
    fn load_mask_volumes(&mut self) -> Result<Self::Payload, Self::Error>;
}

impl OverlayLoaderAdapter {
    pub const fn discovery(self) -> OverlayDiscovery {
        match self {
            Self::ProjectedAnnotations => OverlayDiscovery::ProjectedAnnotations,
            Self::WorldAnnotations => OverlayDiscovery::WorldAnnotations,
            Self::MarkerPoints => OverlayDiscovery::MarkerPoints,
            Self::MarkerSegments => OverlayDiscovery::MarkerSegments,
            Self::MaskVolumes => OverlayDiscovery::MaskVolumes,
        }
    }

    pub const fn semantic(self) -> CompositionSemantic {
        self.discovery().semantic()
    }

    pub fn load<C: OverlayLoadContext>(self, context: &mut C) -> Result<C::Payload, C::Error> {
        match self {
            Self::ProjectedAnnotations => context.load_projected_annotations(),
            Self::WorldAnnotations => context.load_world_annotations(),
            Self::MarkerPoints => context.load_marker_points(),
            Self::MarkerSegments => context.load_marker_segments(),
            Self::MaskVolumes => context.load_mask_volumes(),
        }
    }
}

impl OverlayDiscovery {
    pub const fn semantic(self) -> CompositionSemantic {
        match self {
            Self::ProjectedAnnotations => CompositionSemantic::ProjectedAnnotations,
            Self::WorldAnnotations => CompositionSemantic::WorldAnnotations,
            Self::MarkerPoints => CompositionSemantic::MarkerPoints,
            Self::MarkerSegments => CompositionSemantic::MarkerSegments,
            Self::MaskVolumes => CompositionSemantic::MaskVolumes,
        }
    }

    pub const fn requested(self, intent: RenderIntent) -> bool {
        match self {
            Self::ProjectedAnnotations => intent.projected_annotations,
            Self::WorldAnnotations => intent.world_annotations,
            Self::MarkerPoints => intent.marker_points,
            Self::MarkerSegments => intent.marker_segments,
            Self::MaskVolumes => intent.mask_volumes,
        }
    }
}

pub const BUILTIN_OVERLAYS: [OverlayDescriptor; 5] = [
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.projected-annotations"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::ProjectedAnnotations,
        depth_mode: CompositionDepthMode::Projected,
        loader: OverlayLoaderAdapter::ProjectedAnnotations,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.world-annotations"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::WorldAnnotations,
        depth_mode: CompositionDepthMode::DepthTested,
        loader: OverlayLoaderAdapter::WorldAnnotations,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.marker-points"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::MarkerPoints,
        depth_mode: CompositionDepthMode::DepthTested,
        loader: OverlayLoaderAdapter::MarkerPoints,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.marker-segments"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::MarkerSegments,
        depth_mode: CompositionDepthMode::DepthTested,
        loader: OverlayLoaderAdapter::MarkerSegments,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.mask-volumes"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::MaskVolumes,
        depth_mode: CompositionDepthMode::IntegratedVolume,
        loader: OverlayLoaderAdapter::MaskVolumes,
    },
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverlayRegistry {
    descriptors: Vec<OverlayDescriptor>,
}

impl OverlayRegistry {
    pub fn new(
        descriptors: impl IntoIterator<Item = OverlayDescriptor>,
    ) -> Result<Self, RenderRegistryError> {
        let mut descriptors: Vec<_> = descriptors.into_iter().collect();
        descriptors.sort_by_key(|descriptor| descriptor.id);
        let mut ids = BTreeSet::new();
        let mut semantics = BTreeSet::new();
        for descriptor in &descriptors {
            if descriptor.id.as_str().is_empty() {
                return Err(RenderRegistryError::EmptyOverlayId);
            }
            if !ids.insert(descriptor.id) {
                return Err(RenderRegistryError::DuplicateOverlayId(descriptor.id));
            }
            if !semantics.insert(descriptor.semantic) {
                return Err(RenderRegistryError::DuplicateOverlaySemantic(
                    descriptor.semantic,
                ));
            }
            if descriptor.loader.semantic() != descriptor.semantic {
                return Err(RenderRegistryError::OverlayLoaderSemanticMismatch(
                    descriptor.id,
                ));
            }
        }
        Ok(Self { descriptors })
    }

    pub fn builtin() -> Self {
        let descriptors =
            BUILTIN_OVERLAYS
                .into_iter()
                .filter(|descriptor| match descriptor.semantic {
                    CompositionSemantic::ProjectedAnnotations => {
                        cfg!(feature = "overlay-projected")
                    }
                    CompositionSemantic::WorldAnnotations => cfg!(feature = "overlay-world"),
                    CompositionSemantic::MarkerPoints | CompositionSemantic::MarkerSegments => {
                        cfg!(feature = "overlay-markers")
                    }
                    CompositionSemantic::MaskVolumes => cfg!(feature = "overlay-masks"),
                });
        Self::new(descriptors).expect("built-in overlay IDs and semantics are unique")
    }

    pub fn descriptors(&self) -> &[OverlayDescriptor] {
        &self.descriptors
    }

    pub fn by_id(&self, id: OverlayPluginId) -> Result<&OverlayDescriptor, RenderRegistryError> {
        self.descriptors
            .binary_search_by_key(&id, |descriptor| descriptor.id)
            .map(|index| &self.descriptors[index])
            .map_err(|_| RenderRegistryError::OverlayNotInstalled(id))
    }

    pub fn by_semantic(
        &self,
        semantic: CompositionSemantic,
    ) -> Result<&OverlayDescriptor, RenderRegistryError> {
        self.descriptors
            .iter()
            .find(|descriptor| descriptor.semantic == semantic)
            .ok_or(RenderRegistryError::OverlaySemanticNotInstalled(semantic))
    }

    /// Resolve every requested scientific overlay through the installed registry. The returned
    /// discovery lanes are the only loader contracts an adapter may invoke; missing capabilities
    /// remain explicit rather than being silently dropped by a compositor.
    pub fn discovery_for(
        &self,
        intent: RenderIntent,
    ) -> Result<Vec<OverlayDiscovery>, Vec<CompositionSemantic>> {
        let mut installed = Vec::new();
        let mut unavailable = Vec::new();
        for descriptor in BUILTIN_OVERLAYS {
            let discovery = descriptor.loader.discovery();
            if !discovery.requested(intent) {
                continue;
            }
            match self.by_id(descriptor.id) {
                Ok(installed_descriptor) => installed.push(installed_descriptor.loader.discovery()),
                Err(_) => unavailable.push(descriptor.semantic),
            }
        }
        if unavailable.is_empty() {
            Ok(installed)
        } else {
            Err(unavailable)
        }
    }

    /// Load every requested heterogeneous payload through the exact installed descriptor. The
    /// caller supplies only a typed context; capability selection and adapter dispatch remain in
    /// the registry and missing entries never become silent omissions.
    pub fn load_requested<C: OverlayLoadContext>(
        &self,
        intent: RenderIntent,
        context: &mut C,
    ) -> Result<Vec<(OverlayPluginId, C::Payload)>, OverlayLoadFailure<C::Error>> {
        let requested = self
            .discovery_for(intent)
            .map_err(OverlayLoadFailure::Unavailable)?;
        let mut payloads = Vec::with_capacity(requested.len());
        for discovery in requested {
            let descriptor = self
                .by_semantic(discovery.semantic())
                .expect("discovery_for returned an installed semantic");
            let payload =
                descriptor
                    .loader
                    .load(context)
                    .map_err(|error| OverlayLoadFailure::Loader {
                        plugin: descriptor.id,
                        error,
                    })?;
            payloads.push((descriptor.id, payload));
        }
        Ok(payloads)
    }

    /// Build composition entries from the same installed descriptors used for discovery/loading.
    /// This prevents a second hand-written semantic list from becoming a parallel authority.
    pub fn composition_entries(
        &self,
        mut owner: impl FnMut(CompositionSemantic) -> CompositionOwner,
    ) -> Vec<CompositionEntry> {
        self.descriptors
            .iter()
            .map(|descriptor| CompositionEntry {
                semantic: descriptor.semantic,
                owner: owner(descriptor.semantic),
                depth_mode: descriptor.depth_mode,
            })
            .collect()
    }
}

#[derive(Debug)]
pub enum OverlayLoadFailure<E> {
    Unavailable(Vec<CompositionSemantic>),
    Loader { plugin: OverlayPluginId, error: E },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderRegistryError {
    EmptyRendererId,
    DuplicateRendererId(RendererId),
    DuplicateBackend(RenderBackend),
    CapabilityMismatch(RendererId),
    ExecutionBackendMismatch(RendererId),
    RendererNotInstalled(RendererId),
    BackendNotInstalled(RenderBackend),
    EmptyOverlayId,
    DuplicateOverlayId(OverlayPluginId),
    DuplicateOverlaySemantic(CompositionSemantic),
    OverlayLoaderSemanticMismatch(OverlayPluginId),
    OverlayNotInstalled(OverlayPluginId),
    OverlaySemanticNotInstalled(CompositionSemantic),
}

impl fmt::Display for RenderRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "render capability registry error: {self:?}")
    }
}

impl std::error::Error for RenderRegistryError {}

#[cfg(test)]
mod tests {
    use super::*;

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
        let plan = crate::planner::plan_with_registry(
            intent,
            crate::planner::RenderEnvironment::ALL,
            &only_empty,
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

        let registry = OverlayRegistry::new([
            BUILTIN_OVERLAYS[0],
            BUILTIN_OVERLAYS[2],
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
}
