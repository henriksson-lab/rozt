use super::super::geometry::layer_world_box;
use super::super::model::{
    desktop_frame_size, NativePortableDrawRequest, DEMAND_SCENE_MAX_ITERATIONS,
};
use super::super::overlays::palace_annotation_primitives;
use super::super::rays::{fixed_reference_geometry, portable_demand_world_rays};
use super::super::transfer::{palace_transfer_from_channel_state, scene_opacity_reference};
use crate::session::{portable_scalar_type, LocalSession};
use newvolim_render::LayerRenderLimits;
use palace_frame::{CameraControls, FrameSize};

/// Owner identifiers reserved per channel, so two channels' planned pages can never alias.
pub const DEMAND_SCENE_OWNERS_PER_CHANNEL: u64 = 1_000_000;

pub(crate) struct DemandLayer {
    pub(crate) layer_id: newvolim_scene::LayerId,
    pub(crate) level: u32,
    pub(crate) channels: Vec<newvolim_render::SelectedChannel>,
    pub(crate) dimensions: [u32; 3],
    pub(crate) grid: palace_core::gpu::PortableChunkGrid,
    pub(crate) scalar_type: newvolim_render::PortableScalarType,
    pub(crate) transform: newvolim_scene::LayerTransform,
    pub(crate) minimum: [f32; 3],
    pub(crate) maximum: [f32; 3],
}

/// A scene prepared for the demand route: every visible image layer's geometry, one residency
/// loop per (layer, channel) keyed by a scene-wide ordinal, the transfers, the rays and the
/// scene-wide step and opacity reference. [`assemble_demand_scene`] turns whatever the loops
/// have planned into one shader input; the demand route iterates that with the shader's
/// feedback, and [`full_level_scene_inputs`] plans every chunk up front instead.
pub struct PreparedDemandScene {
    pub(crate) size: FrameSize,
    pub(crate) limits: LayerRenderLimits,
    pub(crate) layers: Vec<DemandLayer>,
    pub(crate) loops: Vec<(usize, u32, u32, palace_core::gpu::PortableResidencyLoop)>,
    pub(crate) transfers: Vec<palace_core::gpu::PortableTransferFunction>,
    pub(crate) owners: Vec<u64>,
    pub(crate) rays: palace_core::gpu::PortableDvrRayTable,
    pub(crate) step: f32,
    pub(crate) opacity_reference: f32,
    pub(crate) surface_events: Vec<Option<palace_core::gpu::PortableSurfaceEvent>>,
    pub(crate) cache_seeded: bool,
}

pub fn prepare_demand_scene(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
) -> Result<PreparedDemandScene, String> {
    prepare_demand_scene_inner(session, request, levels, true, LayerRenderLimits::new(4, 4))
}

pub(crate) fn prepare_demand_scene_inner(
    session: &LocalSession,
    request: NativePortableDrawRequest,
    levels: &[u32],
    include_rays: bool,
    limits: LayerRenderLimits,
) -> Result<PreparedDemandScene, String> {
    let _profile = super::super::profile::Span::new("prepare_scene", request.width, request.height);
    let size = desktop_frame_size(request.width, request.height, 1)?;
    let controls = CameraControls {
        focus_xyz: request.focus_xyz,
        orientation: request.orientation,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    session
        .dataset_root()
        .ok_or_else(|| "open a local OME-Zarr dataset before rendering".to_owned())?;
    // The plan's requests, one per visible image layer in scene order, each at its own level.
    let requests = session
        .local_layer_render_requests_at_levels(limits, levels)
        .map_err(|error| error.to_string())?;
    if requests.is_empty() {
        return Err("demand-driven scene rendering needs at least one image layer".into());
    }
    let mut layers = Vec::with_capacity(requests.len());
    let mut total_channels = 0_usize;
    for (request, &level) in requests.iter().zip(levels) {
        let channels = request.layer.channels.clone();
        if channels.is_empty() {
            return Err("demand-driven scene rendering admits layers with enabled channels".into());
        }
        total_channels += channels.len();
        let source = &request.source;
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.spatial_shape(axis) as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.spatial_chunk_shape(axis) as u32);
        let grid = palace_core::gpu::PortableChunkGrid::new(dimensions, chunk_shape)
            .ok_or("source chunk grid is not admitted")?;
        // The layer occupies the same physical box at every level, so its AABB and the camera
        // rays are independent of which level is resident — but the *transform* must be the
        // chosen level's own, or a coarser array would be rendered at the finest level's extent.
        let transform = session
            .portable_layer_level_transform(request.layer.layer_id, level)
            .map_err(|error| error.to_string())?;
        let (minimum, maximum) = layer_world_box(transform, [0; 3], dimensions);
        layers.push(DemandLayer {
            layer_id: request.layer.layer_id,
            level,
            channels,
            dimensions,
            grid,
            scalar_type: portable_scalar_type(&source.dtype).map_err(|error| error.to_string())?,
            transform,
            minimum,
            maximum,
        });
    }
    if total_channels > palace_core::gpu::PortableResidencyTag::MAX_CHANNELS as usize {
        return Err(format!(
            "demand-driven scene rendering admits at most {} enabled channels across its layers",
            palace_core::gpu::PortableResidencyTag::MAX_CHANNELS
        ));
    }
    // The scene box is the union of the layer boxes; the camera is fitted to the first layer,
    // whose geometry is the scene's reference, and every ray is clipped to the union so a layer
    // outside the reference's box is still marched.
    let scene_minimum: [f32; 3] = std::array::from_fn(|axis| {
        layers
            .iter()
            .map(|layer| layer.minimum[axis])
            .fold(f32::INFINITY, f32::min)
    });
    let scene_maximum: [f32; 3] = std::array::from_fn(|axis| {
        layers
            .iter()
            .map(|layer| layer.maximum[axis])
            .fold(f32::NEG_INFINITY, f32::max)
    });
    let (reference_transform, reference_dimensions) = fixed_reference_geometry(session)?;
    let nominal_step = layers
        .iter()
        .map(|layer| demand_scene_step_size(layer.transform))
        .fold(f32::INFINITY, f32::min);
    let rays: palace_core::gpu::PortableDvrRayTable = {
        let _profile =
            super::super::profile::Span::new("camera_rays", request.width, request.height);
        if include_rays {
            let basis = palace_frame::camera_ray_basis_for_geometry(
                [
                    reference_dimensions[2],
                    reference_dimensions[1],
                    reference_dimensions[0],
                ],
                [
                    reference_transform.scale[2].abs() as f32,
                    reference_transform.scale[1].abs() as f32,
                    reference_transform.scale[0].abs() as f32,
                ],
                controls,
            )
            .map_err(|error| error.to_string())?;
            let origin = std::array::from_fn(|axis| {
                (f64::from(basis.origin[2 - axis]) + reference_transform.translation[axis]) as f32
            });
            let compact = palace_core::gpu::PortableDvrCamera::new(
                size.width,
                size.height,
                origin,
                basis.forward,
                basis.right,
                basis.up,
                basis.focal_scale,
                scene_minimum,
                scene_maximum,
            )
            .filter(|camera| {
                camera.maximum_span() / nominal_step
                    <= palace_core::gpu::PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32
            });
            if let Some(camera) =
                compact.filter(|_| std::env::var_os("ROZT_EXPLICIT_SCENE_RAYS").is_none())
            {
                palace_core::gpu::PortableDvrRayTable::from_camera(camera)
            } else {
                portable_demand_world_rays(
                    reference_dimensions,
                    size,
                    controls,
                    reference_transform,
                    scene_minimum,
                    scene_maximum,
                )?
                .into()
            }
        } else {
            Vec::new().into()
        }
    };
    let surface_events = {
        let _profile =
            super::super::profile::Span::new("surface_events", request.width, request.height);
        if include_rays {
            let root = session
                .dataset_root()
                .ok_or_else(|| "open a local OME-Zarr dataset before rendering".to_owned())?;
            let physical_surfaces = palace_annotation_primitives(session, &root, size, controls)?
                .into_iter()
                .filter(|primitive| {
                    primitive.kind() == palace_core::gpu::ProjectedPrimitiveKind::Triangle
                        && primitive.annotation_id() > (1_u32 << 31)
                })
                .collect::<Vec<_>>();
            if physical_surfaces.is_empty() {
                // An empty event table is the scene contract's compact "no surfaces" form. Building
                // and then cloning one `None` per pixel cost several MiB on every ordinary frame.
                Vec::new()
            } else {
                palace_core::gpu::projected_triangle_surface_events(
                    size.width,
                    size.height,
                    &physical_surfaces,
                )
                .ok_or("physical surface projection exceeds the frame extent")?
            }
        } else {
            Vec::new()
        }
    };
    // Half a voxel is the preferred sampling rate, but the portable shader deliberately bounds
    // every ray to MAX_DVR_SAMPLES_PER_RAY.  A long oblique ray through an anisotropic volume can
    // exceed that bound at a fine pyramid level even though the camera, pages and volume are all
    // otherwise valid.  Fit only those frames to the bound rather than rejecting the whole
    // packet.  This is based on the actual clipped camera rays, so ordinary views retain the
    // nominal half-voxel step and empty pixels do not make sampling coarser.
    let step = if rays.camera().is_some() {
        nominal_step
    } else {
        demand_scene_step_fitting_rays(nominal_step, &rays)
    };
    let opacity_reference = scene_opacity_reference(
        session,
        std::array::from_fn(|axis| (scene_maximum[axis] - scene_minimum[axis]).abs()),
    )?;

    // One residency loop per (layer, channel), numbered by a scene-wide ordinal: every
    // demand-resident channel resolves through one page table and one request table, so the
    // ordinal is what keeps two layers' chunks — or two channels' — from colliding on a key,
    // and owner ranges are spaced by it so no two pages can alias.
    let mut loops = Vec::new();
    let mut transfers = Vec::new();
    let mut owners = Vec::new();
    let mut ordinal = 0_u32;
    let mut cache_seeded = false;
    for (layer_index, layer) in layers.iter().enumerate() {
        for channel in &layer.channels {
            let tag = palace_core::gpu::PortableResidencyTag::compose(ordinal, layer.level)
                .ok_or_else(|| "source level is outside the portable residency key".to_owned())?;
            let owner_base = 1 + u64::from(ordinal) * DEMAND_SCENE_OWNERS_PER_CHANNEL;
            let mut residency = palace_core::gpu::PortableResidencyLoop::new(
                tag,
                layer.grid,
                owner_base,
                4_096,
                16,
                DEMAND_SCENE_MAX_ITERATIONS,
            )
            .ok_or_else(|| "demand-driven residency loop could not be started".to_owned())?;
            if let Some(plan) = session
                .most_recent_packed_plan(layer.layer_id, layer.level, channel.source_index)
                .map_err(|error| error.to_string())?
            {
                if residency.seed_plan(&plan).is_some() {
                    cache_seeded = true;
                }
            }
            loops.push((layer_index, channel.source_index, tag, residency));
            transfers.push(palace_transfer_from_channel_state(&channel.state)?);
            owners.push(owner_base);
            ordinal += 1;
        }
    }
    Ok(PreparedDemandScene {
        size,
        limits,
        layers,
        loops,
        transfers,
        owners,
        rays,
        step,
        opacity_reference,
        surface_events,
        cache_seeded,
    })
}

/// One shader input from whatever the loops have planned: read and bind each channel's planned
/// pages, build the shared residency map, and assemble the ordered layers. The four static page
/// bindings are shared by every channel of every layer, so each channel's pages sit at its own
pub fn demand_scene_layer_pages(
    session: &LocalSession,
    limits: LayerRenderLimits,
    layer_id: newvolim_scene::LayerId,
    level: u32,
    residency: &palace_core::gpu::PortableResidencyLoop,
    channel: u32,
    owner_base: u64,
) -> Result<Vec<palace_core::gpu::PortableTensorPage>, String> {
    if residency.plan().chunks().is_empty() {
        // The placeholder still needs this channel's own owner: page owners must not alias across
        // the whole scene, so a shared placeholder owner makes a multi-channel bootstrap frame
        // unadmittable.
        return Ok(vec![palace_core::gpu::PortableTensorPage::new(
            owner_base,
            vec![0],
        )
        .ok_or("placeholder page is not admitted")?]);
    }
    if let Some(pages) = session
        .packed_pages_for_plan(layer_id, level, channel, residency.plan())
        .map_err(|error| error.to_string())?
    {
        return Ok(pages);
    }
    // Chunk words from the session cache (disk only for chunks no frame has read), placed by
    // the shared page assembler the browser uses too.
    let indices: Vec<u32> = residency
        .plan()
        .chunks()
        .iter()
        .map(|chunk| chunk.chunk_index)
        .collect();
    let words = session
        .layer_chunk_words_cached(limits, layer_id, level, channel, &indices)
        .map_err(|error| error.to_string())?;
    let by_index: std::collections::HashMap<u32, &[u32]> = indices
        .iter()
        .copied()
        .zip(words.iter().map(|words| words.as_slice()))
        .collect();
    let words = newvolim_residency::assemble_pages(residency.plan(), |index| {
        by_index.get(&index).copied()
    })?;
    let pages: Vec<_> = words
        .into_iter()
        .zip(residency.plan().page_owners())
        .map(|(words, owner)| {
            palace_core::gpu::PortableTensorPage::new(*owner, words)
                .ok_or_else(|| "planned page exceeds the portable page bound".to_owned())
        })
        .collect::<Result<_, _>>()?;
    session
        .remember_packed_pages(layer_id, level, channel, residency.plan(), &pages)
        .map_err(|error| error.to_string())?;
    Ok(pages)
}

/// Physical step size: half the finest voxel spacing, matching the existing scene adapter.
pub fn demand_scene_step_size(transform: newvolim_scene::LayerTransform) -> f32 {
    transform
        .scale
        .iter()
        .map(|value| value.abs() as f32 * 0.5)
        .filter(|value| value.is_finite() && *value > 0.0)
        .fold(f32::INFINITY, f32::min)
}

pub(crate) fn demand_scene_step_fitting_rays(
    nominal_step: f32,
    rays: &[palace_core::gpu::PortableRayInterval],
) -> f32 {
    let longest = rays
        .iter()
        .map(|ray| (ray.far() - ray.near()).max(0.0))
        .fold(0.0_f32, f32::max);
    let bounded =
        longest / palace_core::gpu::PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32;
    // Leave a few ulps of headroom: `ceil(span / step)` is the admission check and division can
    // otherwise round just above the integer limit on a boundary case.
    nominal_step.max(bounded * (1.0 + 4.0 * f32::EPSILON))
}
