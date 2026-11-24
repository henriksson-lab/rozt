#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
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
                // One Palace ray march composes every enabled channel (palace
                // `MAX_RAYCAST_CHANNELS`).
                max_enabled_channels: Some(newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS),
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

pub const BACKEND_ORDER: [RenderBackend; 5] = [
    RenderBackend::EmptyScene,
    RenderBackend::PalaceNativeScene,
    RenderBackend::PortableDemandScene,
    RenderBackend::PortableStaticScene,
    RenderBackend::PortableWgpuScene,
];
