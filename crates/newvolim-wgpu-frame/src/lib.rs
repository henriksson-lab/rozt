//! Reusable bounded native WGPU portable-frame renderer.
//!
//! Source discovery, command-line parsing, and output-file policy belong to the binary. This
//! library accepts validated in-memory render inputs so desktop and headless callers share the
//! fixed page-table, typed-volume, and annotation packet contracts.

#[allow(dead_code)]
mod implementation;

pub use implementation::{
    encode_pfm, encode_pgm, encode_ppm, pack_portable_scene_channels, pack_portable_scene_layers,
    portable_scene_ray_ranges, prepare_portable_scene_gpu_packet, render_portable_camera_draw,
    render_portable_draw, render_portable_scene_camera_draw, render_u16_orthogonal,
    OrthogonalVolumeInput, PortableSceneGpuPacket, RayAxis, RenderTiming, RenderedProjection,
    MAX_ORTHOGONAL_VOLUME_BYTES, MAX_PORTABLE_SCENE_CHANNELS, MAX_PORTABLE_SCENE_RAY_STEPS,
};
