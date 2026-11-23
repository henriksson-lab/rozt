//! Bounded volume-frame encoding helpers.
use crate::render::telemetry::{
    PortablePhaseTelemetry, RenderCacheTelemetry, RenderedFrameTelemetry, RenderedObjectCounts,
};
use newvolim_protocol::{FrameCodec, FrameRenderer};

/// Stable internal renderer identity. Presentation labels are derived from this value and must
/// never be parsed to recover scheduling or wire semantics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RenderBackendIdentity {
    PalaceVulkan,
    PortableEmpty,
    PortableDemand,
    PortablePalace,
    PortableNative,
    VulkanFallback,
}

impl RenderBackendIdentity {
    pub(crate) const fn telemetry_label(self, convergence: FrameConvergence) -> &'static str {
        match (self, convergence) {
            (Self::PalaceVulkan, FrameConvergence::Preview) => "palace-vulkan-preview",
            (Self::PalaceVulkan, FrameConvergence::Final) => "palace-vulkan-final",
            (Self::PortableEmpty, _) => "portable-empty",
            (Self::PortableDemand, _) => "portable-demand",
            (Self::PortablePalace, _) => "portable-palace",
            (Self::PortableNative, _) => "portable-native",
            (Self::VulkanFallback, _) => "vulkan",
        }
    }

    pub(crate) const fn wire_renderer(self) -> FrameRenderer {
        match self {
            Self::PalaceVulkan => FrameRenderer::PalaceVulkan,
            Self::PortableEmpty
            | Self::PortableDemand
            | Self::PortablePalace
            | Self::PortableNative => FrameRenderer::Portable,
            Self::VulkanFallback => FrameRenderer::VulkanFallback,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameConvergence {
    Preview,
    Final,
}

impl FrameConvergence {
    pub(crate) const fn is_final(self) -> bool {
        matches!(self, Self::Final)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VolumeImageCodec {
    Png,
    LosslessWebp,
    LossyWebp(u8),
}

impl VolumeImageCodec {
    pub(crate) const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::LosslessWebp | Self::LossyWebp(_) => "image/webp",
        }
    }
    pub(crate) const fn wire_codec(self) -> FrameCodec {
        match self {
            Self::Png => FrameCodec::Png,
            Self::LosslessWebp => FrameCodec::LosslessWebp,
            Self::LossyWebp(_) => FrameCodec::LossyWebp,
        }
    }
}

pub(crate) struct RenderedFrame {
    pub(crate) payload: RenderedFramePayload,
    pub(crate) objects: RenderedObjectCounts,
    pub(crate) telemetry: RenderedFrameTelemetry,
    pub(crate) backend: RenderBackendIdentity,
    pub(crate) convergence: FrameConvergence,
    pub(crate) _source_read_leases:
        std::sync::Arc<Vec<crate::jobs::admission::leases::DatasetLeaseGuard>>,
}

pub(crate) struct RenderedFramePayload {
    pub(crate) color: Vec<u8>,
    pub(crate) mime_type: &'static str,
    pub(crate) codec: FrameCodec,
    pub(crate) depth: Option<Vec<u8>>,
}

pub(crate) struct VolumeRenderFrame {
    pub(crate) png: Vec<u8>,
    pub(crate) mime_type: &'static str,
    pub(crate) codec: VolumeImageCodec,
    pub(crate) ray_distance_pfm: Option<Vec<u8>>,
    pub(crate) backend: RenderBackendIdentity,
    pub(crate) convergence: FrameConvergence,
    pub(crate) native_timings: Option<palace_frame::PersistentRenderTimings>,
    pub(crate) portable_gpu_ms: f64,
    pub(crate) attachment_ms: f64,
    pub(crate) overlay_ms: f64,
    pub(crate) encode_ms: f64,
    pub(crate) annotation_projection_ms: f64,
    pub(crate) cache: RenderCacheTelemetry,
    pub(crate) portable_phases: PortablePhaseTelemetry,
}
#[cfg(feature = "renderer-native")]
use newvolim_portable::session::LocalSession;
#[cfg(feature = "renderer-native")]
use newvolim_render::overlay::MarkerSet;
#[cfg(feature = "renderer-native")]
use palace_frame::{
    FrameSize, NativeMaskVolume, NativeProjectedMarker, ScalarPlacement, ScalarRenderMode,
    ScalarTransfer, ScalarVolumeSelection, ScalarVolumeSource,
};
#[cfg(feature = "renderer-native")]
use std::path::PathBuf;
#[cfg(feature = "renderer-native")]
use std::sync::Arc;

/// Camera-invariant Palace source recipe, materialized once per installed scene revision.
///
/// A camera request only clones these two `Arc`s. In particular, it does not rediscover the
/// session's visible layers, rebuild transfer functions, or allocate/copy source paths. Palace's
/// own persistent renderer remains responsible for the corresponding operator/GPU caches.
#[cfg(feature = "renderer-native")]
#[derive(Clone)]
pub(crate) struct PreparedNativeVolume {
    pub(crate) root: Arc<PathBuf>,
    pub(crate) transfers: Arc<[(ScalarVolumeSource, ScalarTransfer)]>,
}

pub(crate) fn encode_portable_volume_transport(
    attachments: &palace_core::gpu::PortableFrameAttachments,
    wants_depth: bool,
    codec: VolumeImageCodec,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let image = match codec {
        VolumeImageCodec::Png => {
            palace_png::encode_portable_for_transport(attachments, false)
                .into_parts()
                .0
        }
        VolumeImageCodec::LosslessWebp => palace_png::encode_rgba_webp_parts(
            attachments.width,
            attachments.height,
            &attachments.rgba,
        )?,
        VolumeImageCodec::LossyWebp(quality) => palace_png::encode_rgba_webp_lossy_parts(
            attachments.width,
            attachments.height,
            &attachments.rgba,
            f32::from(quality),
        )?,
    };
    let depth = if wants_depth {
        let depth = palace_png::RayDistanceFrame::new(
            attachments.width,
            attachments.height,
            attachments.first_opacity_distance.clone(),
        )
        .map_err(|error| error.to_string())?;
        Some(palace_png::encode_ray_distance_pfm(&depth))
    } else {
        None
    };
    Ok((image, depth))
}

#[cfg(feature = "renderer-native")]
pub(crate) fn encode_palace_volume_transport(
    attachments: &palace_png::FrameAttachments,
    wants_depth: bool,
    codec: VolumeImageCodec,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let image = match codec {
        VolumeImageCodec::Png => palace_png::encode_rgba(attachments.color()),
        VolumeImageCodec::LosslessWebp => palace_png::encode_rgba_webp(attachments.color())?,
        VolumeImageCodec::LossyWebp(quality) => palace_png::encode_rgba_webp_lossy_parts(
            attachments.color().width(),
            attachments.color().height(),
            attachments.color().pixels(),
            f32::from(quality),
        )?,
    };
    let depth = wants_depth
        .then(|| {
            attachments
                .ray_distance()
                .map(palace_png::encode_ray_distance_pfm)
        })
        .flatten();
    Ok((image, depth))
}

#[cfg(feature = "renderer-native")]
pub(crate) fn palace_native_scalar_request(session: &LocalSession) -> Option<PreparedNativeVolume> {
    // Diagnostic override for same-scene portable/native acceptance comparisons.
    if std::env::var_os("ROZT_FORCE_PORTABLE_VOLUME").is_some() {
        return None;
    }
    let native = session.palace_native_scalar_channels()?;
    let root = Arc::new(native.first()?.root.clone());
    // Scene controls stay in the primary image's fitted camera even when it is hidden.
    // Native fitting currently uses its first selected source. Retain the compact
    // portable camera route when only secondary sources are visible.
    if root.as_path() != session.dataset_root()?.as_path() {
        return None;
    }
    let channels = native
        .into_iter()
        .map(|native| {
            let rotation = native.placement.rotation_matrix();
            let placement = ScalarPlacement::new(std::array::from_fn(|palace_row| {
                let xyz_row = 2 - palace_row;
                std::array::from_fn(|column| {
                    if column < 3 {
                        rotation[xyz_row][2 - column] as f32
                    } else {
                        native.placement.translation_xyz[xyz_row] as f32
                    }
                })
            }))
            .ok()?;
            Some((
                ScalarVolumeSource {
                    root: native.root,
                    selection: ScalarVolumeSelection {
                        source_revision: native.source_revision,
                        source_index: native.source_index,
                        timepoint: native.timepoint,
                        channel_axis: native.channel_axis,
                        time_axis: native.time_axis,
                        spatial_axes_xyz: native.spatial_axes_xyz,
                    },
                },
                ScalarTransfer {
                    window: [
                        native.channel.window.start as f32,
                        native.channel.window.end as f32,
                    ],
                    color_srgb: native.channel.color_srgb,
                    opacity: native.channel.opacity,
                    inverted: native.channel.inverted,
                    opacity_reference_scale: native.opacity_reference_scale,
                    placement,
                    displacement: native.displacement.as_ref().and_then(|displacement| {
                        let field = &displacement.field;
                        let axes: Vec<u32> = field.field_axes().ok()?.iter().map(|axis| *axis as u32).collect();
                        // The base grid and every level (summed by the raycaster).
                        let grids = std::iter::once(field.base_only())
                            .chain((0..field.levels.len()).filter_map(|index| field.level_only(index)));
                        let levels: Vec<_> = grids
                            .map(|grid| palace_frame::RayDisplacementLevel {
                                axes: axes.clone(),
                                origin: grid.origin_um.iter().map(|value| *value as f32).collect(),
                                spacing: grid.spacing_um.iter().map(|value| *value as f32).collect(),
                                counts: grid.counts().map(|count| count as u32),
                                coefficients: std::sync::Arc::from(grid.interleaved_xyz_f32()),
                            })
                            .collect();
                        Some(palace_frame::register_scalar_displacement(
                            palace_frame::RayDisplacement {
                                physical_offset_xyz: displacement
                                    .physical_offset_xyz
                                    .map(|value| value as f32),
                                unit_scale: displacement.unit_scale as f32,
                                levels,
                            },
                        ))
                    }),
                    render_mode: match native.channel.volume_mode {
                        newvolim_scene::ChannelVolumeMode::Volume => ScalarRenderMode::Volume,
                        newvolim_scene::ChannelVolumeMode::Isosurface => {
                            ScalarRenderMode::Isosurface {
                                value: native.channel.isosurface_value,
                            }
                        }
                    },
                },
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(PreparedNativeVolume {
        root,
        transfers: channels.into(),
    })
}

#[cfg(feature = "renderer-native")]
pub(crate) fn palace_native_masks(markers: &MarkerSet) -> Option<Vec<NativeMaskVolume>> {
    markers
        .masks
        .iter()
        .map(|mask| {
            if mask.cache_id == 0
                || mask.palette_indices.is_empty()
                || mask
                    .voxel_size_xyz
                    .iter()
                    .any(|value| !value.is_finite() || *value <= 0.0)
            {
                return None;
            }
            let rotation = mask.placement.rotation_matrix();
            // inverse rotation is the transpose. Input columns are scene Z,Y,X while output rows
            // are native voxel X,Y,Z, hence the explicit axis reversal.
            let scene_zyx_to_voxel_xyz = std::array::from_fn(|native_axis| {
                let inverse_row = std::array::from_fn::<_, 3, _>(|scene_xyz_axis| {
                    rotation[scene_xyz_axis][native_axis]
                });
                std::array::from_fn(|column| {
                    if column < 3 {
                        (inverse_row[2 - column] / f64::from(mask.voxel_size_xyz[native_axis]))
                            as f32
                    } else {
                        (-inverse_row
                            .iter()
                            .zip(mask.placement.translation_xyz)
                            .map(|(coefficient, translation)| coefficient * translation)
                            .sum::<f64>()
                            / f64::from(mask.voxel_size_xyz[native_axis]))
                            as f32
                    }
                })
            });
            let pack = |rgba: [u8; 4]| u32::from_le_bytes(rgba);
            Some(NativeMaskVolume {
                cache_id: mask.cache_id,
                dimensions_xyz: mask.dimensions_xyz,
                occupied_min_xyz: mask.occupied_min_xyz,
                occupied_max_xyz: mask.occupied_max_xyz,
                scene_zyx_to_voxel_xyz,
                palette_indices: mask.palette_indices.clone(),
                palette_rgba: mask
                    .palette
                    .iter()
                    .copied()
                    .map(pack)
                    .collect::<Vec<_>>()
                    .into(),
                default_rgba: pack(mask.rgba),
                shaded: mask.shaded,
                surface_only: mask.surface_only,
                exclude_volume_boundary: mask.exclude_volume_boundary,
            })
        })
        .collect()
}

#[cfg(feature = "renderer-native")]
pub(crate) fn palace_native_markers(
    markers: &MarkerSet,
    camera: &newvolim_render::overlay::ProjectionCamera,
    size: FrameSize,
) -> Option<Vec<NativeProjectedMarker>> {
    if !markers.segments.is_empty() || markers.points.len() > 1_000_000 {
        return None;
    }
    Some(
        markers
            .points
            .iter()
            .filter_map(|point| {
                let projection = camera.project(point.position_zyx, size.width, size.height)?;
                let scale = camera.pixels_per_unit(projection.forward_distance, size.height);
                let radius = (point.radius_world.max(0.0) * scale)
                    .max(point.radius_pixels)
                    .clamp(
                        newvolim_render::overlay::MIN_MARKER_RADIUS_PIXELS,
                        newvolim_render::overlay::MAX_MARKER_RADIUS_PIXELS,
                    );
                (radius.is_finite() && scale.is_finite() && scale > 0.0).then_some(
                    NativeProjectedMarker {
                        center_pixel: projection.pixel,
                        center_distance: projection.ray_distance,
                        depth_radius: radius / scale,
                        radius_pixels: radius,
                        rgba: point.rgba,
                    },
                )
            })
            .collect(),
    )
}
