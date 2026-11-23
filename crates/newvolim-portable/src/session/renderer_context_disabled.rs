/// Zero-cost renderer context installed when no GPU-backed portable renderer capability is
/// compiled. Keeping the state type available lets dataset/session code remain backend-neutral;
/// no WGPU or Palace-WGPU dependency is linked into this build.
#[derive(Clone, Debug, Default)]
pub struct PortableRendererContext {
    pub(super) mesh_resources:
        std::sync::Arc<std::sync::Mutex<super::mesh_resources::MeshResourceCache>>,
}
