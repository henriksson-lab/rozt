use std::{
    collections::BTreeSet,
    fmt,
    sync::{Arc, OnceLock},
};

use crate::{
    planner::backend::{BackendCapabilities, RenderBackend, RenderIntent},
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
    descriptors: Arc<[RendererDescriptor]>,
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
        Ok(Self {
            descriptors: descriptors.into(),
        })
    }

    pub fn builtin() -> Self {
        static BUILTIN: OnceLock<RendererRegistry> = OnceLock::new();
        BUILTIN
            .get_or_init(|| {
                Self::new(BUILTIN_RENDERERS.iter().copied())
                    .expect("built-in renderer IDs, backends, and capabilities are unique")
            })
            .clone()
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

/// Compile-time host renderer catalogue. Feature selection changes this slice at build time;
/// planning clones only its shared `Arc`, never reconstructing capability records per frame.
pub const BUILTIN_RENDERERS: &[RendererDescriptor] = &[
    #[cfg(feature = "renderer-empty")]
    RendererDescriptor::for_backend(RenderBackend::EmptyScene),
    #[cfg(feature = "renderer-palace")]
    RendererDescriptor::for_backend(RenderBackend::PalaceNativeScene),
    #[cfg(feature = "renderer-demand")]
    RendererDescriptor::for_backend(RenderBackend::PortableDemandScene),
    #[cfg(feature = "renderer-static")]
    RendererDescriptor::for_backend(RenderBackend::PortableStaticScene),
    #[cfg(feature = "renderer-wgpu")]
    RendererDescriptor::for_backend(RenderBackend::PortableWgpuScene),
];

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
    /// Exhaustive backend-neutral geometry this extension may emit. Scientific annotation kinds
    /// register against these capabilities instead of adding renderer-specific variants.
    pub primitives: AnnotationPrimitiveCapabilities,
    pub loader: OverlayLoaderAdapter,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnnotationPrimitiveCapabilities {
    pub points: bool,
    pub segments: bool,
    pub triangles: bool,
}

impl AnnotationPrimitiveCapabilities {
    pub const NONE: Self = Self {
        points: false,
        segments: false,
        triangles: false,
    };
    pub const ALL: Self = Self {
        points: true,
        segments: true,
        triangles: true,
    };
    pub const POINTS: Self = Self {
        points: true,
        segments: false,
        triangles: false,
    };
    pub const SEGMENTS: Self = Self {
        points: false,
        segments: true,
        triangles: false,
    };

    pub const fn contains(self, required: Self) -> bool {
        (!required.points || self.points)
            && (!required.segments || self.segments)
            && (!required.triangles || self.triangles)
    }
}

impl OverlayDescriptor {
    pub const fn accepts_primitives(self, required: AnnotationPrimitiveCapabilities) -> bool {
        self.primitives.contains(required)
    }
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
    /// Exhaustive semantic discovery lanes understood by the renderer-core contract. Host
    /// plugins provide descriptors for these lanes under opaque IDs; discovery must never
    /// enumerate the built-in plugin IDs because a host may replace one descriptor by semantic.
    pub const ALL: [Self; 5] = [
        Self::ProjectedAnnotations,
        Self::WorldAnnotations,
        Self::MarkerPoints,
        Self::MarkerSegments,
        Self::MaskVolumes,
    ];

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
        primitives: AnnotationPrimitiveCapabilities::ALL,
        loader: OverlayLoaderAdapter::ProjectedAnnotations,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.world-annotations"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::WorldAnnotations,
        depth_mode: CompositionDepthMode::DepthTested,
        primitives: AnnotationPrimitiveCapabilities::ALL,
        loader: OverlayLoaderAdapter::WorldAnnotations,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.marker-points"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::MarkerPoints,
        depth_mode: CompositionDepthMode::DepthTested,
        primitives: AnnotationPrimitiveCapabilities::POINTS,
        loader: OverlayLoaderAdapter::MarkerPoints,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.marker-segments"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::MarkerSegments,
        depth_mode: CompositionDepthMode::DepthTested,
        primitives: AnnotationPrimitiveCapabilities::SEGMENTS,
        loader: OverlayLoaderAdapter::MarkerSegments,
    },
    OverlayDescriptor {
        id: OverlayPluginId::new("rozt.overlay.mask-volumes"),
        version: CapabilityVersion::V1,
        semantic: CompositionSemantic::MaskVolumes,
        depth_mode: CompositionDepthMode::IntegratedVolume,
        primitives: AnnotationPrimitiveCapabilities::NONE,
        loader: OverlayLoaderAdapter::MaskVolumes,
    },
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverlayRegistry {
    descriptors: Arc<[OverlayDescriptor]>,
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
        Ok(Self {
            descriptors: descriptors.into(),
        })
    }

    pub fn builtin() -> Self {
        static BUILTIN: OnceLock<OverlayRegistry> = OnceLock::new();
        BUILTIN
            .get_or_init(|| {
                Self::new(BUILTIN_OVERLAYS.into_iter().filter(
                    |descriptor| match descriptor.semantic {
                        CompositionSemantic::ProjectedAnnotations => {
                            cfg!(feature = "overlay-projected")
                        }
                        CompositionSemantic::WorldAnnotations => cfg!(feature = "overlay-world"),
                        CompositionSemantic::MarkerPoints | CompositionSemantic::MarkerSegments => {
                            cfg!(feature = "overlay-markers")
                        }
                        CompositionSemantic::MaskVolumes => cfg!(feature = "overlay-masks"),
                    },
                ))
                .expect("built-in overlay IDs and semantics are unique")
            })
            .clone()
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
        for discovery in OverlayDiscovery::ALL {
            if !discovery.requested(intent) {
                continue;
            }
            match self.by_semantic(discovery.semantic()) {
                Ok(installed_descriptor) => installed.push(installed_descriptor.loader.discovery()),
                Err(_) => unavailable.push(discovery.semantic()),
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

/// One immutable host composition boundary. A planner, loader and executor receive registries
/// from the same value, so a custom renderer catalogue cannot accidentally plan against the
/// process-wide built-in overlay set (or vice versa).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderExtensions {
    renderers: RendererRegistry,
    overlays: OverlayRegistry,
}

impl RenderExtensions {
    pub fn new(renderers: RendererRegistry, overlays: OverlayRegistry) -> Self {
        Self {
            renderers,
            overlays,
        }
    }

    pub fn builtin() -> &'static Self {
        static BUILTIN: OnceLock<RenderExtensions> = OnceLock::new();
        BUILTIN.get_or_init(|| Self::new(RendererRegistry::builtin(), OverlayRegistry::builtin()))
    }

    pub const fn renderers(&self) -> &RendererRegistry {
        &self.renderers
    }

    pub const fn overlays(&self) -> &OverlayRegistry {
        &self.overlays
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
mod tests;
