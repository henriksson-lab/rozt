use super::super::error::PortableRenderFailure;
use super::super::geometry::{scene_to_source_rows, source_layer_world_box};
use super::super::projection::palace_scalar_encoding;
use super::prepare::{demand_scene_layer_pages, PreparedDemandScene};
use crate::session::LocalSession;
pub fn assemble_demand_scene(
    session: &LocalSession,
    scene: &PreparedDemandScene,
) -> Result<
    (
        palace_core::gpu::PortableDvrSceneFrameInput,
        palace_core::gpu::PortablePageTable,
    ),
    PortableRenderFailure,
> {
    let _profile =
        super::super::profile::Span::new("assemble_pages", scene.size.width, scene.size.height);
    // Per-channel plans can each fit while their combined static bindings do not.
    // Preserve ResourceBound here so the caller retries the existing coarser levels.
    let required_pages: usize = scene
        .loops
        .iter()
        .map(|(_, _, _, residency)| residency.plan().page_owners().len())
        .sum();
    if required_pages > palace_core::gpu::PortableDvrPageFrameInput::MAX_PAGES {
        return Err(PortableRenderFailure::resource_bound(format!(
            "demand-driven scene needs {required_pages} static pages, beyond the portable bound"
        )));
    }
    let mut table = palace_core::gpu::PortablePageTable::new(4_096, 16)
        .ok_or("demand-driven residency map could not be built")?;
    let mut scene_layers = Vec::with_capacity(scene.layers.len());
    let mut loop_index = 0_usize;
    for layer in &scene.layers {
        let mut scene_channels = Vec::with_capacity(layer.channels.len());
        for selected in &layer.channels {
            let (_, source_index, tag, residency) = &scene.loops[loop_index];
            table
                .insert_plan(residency.plan())
                .ok_or("two demand-resident channels collided in one residency map")?;
            let pages = demand_scene_layer_pages(
                session,
                scene.limits,
                layer.layer_id,
                layer.level,
                residency,
                *source_index,
                scene.owners[loop_index],
            )?;
            // The page plan already gives exact chunk spans. Record decoded per-chunk bounds in
            // the same hash slots as residency so isosurfaces can conservatively reject chunks
            // that cannot cross their threshold. This is derived from the words actually bound
            // for this frame, so cache reuse cannot leave stale acceleration metadata behind.
            let ranges = session
                .packed_plan_scalar_ranges(
                    layer.layer_id,
                    layer.level,
                    *source_index,
                    residency.plan(),
                    &pages,
                    layer.scalar_type,
                )
                .map_err(|error| error.to_string())?;
            let chunk_range_skipping = selected.state.volume_mode
                == newvolim_scene::ChannelVolumeMode::Isosurface
                // On small working sets the additional range lookup costs more than the saved
                // scalar fetches even when most chunks are empty. DDA skipping is admitted only
                // for a genuinely large sparse set, where crossing chunk interiors dominates.
                && ranges.len() >= 64
                && ranges
                    .iter()
                    .flatten()
                    .filter(|range| {
                        range[1] < selected.state.isosurface_value
                            || range[0] >= selected.state.isosurface_value
                    })
                    .count()
                    * 20
                    >= ranges.len() * 19;
            for (chunk, range) in residency.plan().chunks().iter().zip(ranges) {
                if let Some([minimum, maximum]) = range {
                    let key = palace_core::gpu::PortableFeedbackKey::new(chunk.chunk_index, *tag)
                        .ok_or("planned chunk has an invalid residency key")?;
                    table
                        .set_scalar_range(key, minimum, maximum)
                        .ok_or("planned chunk range has no residency entry")?;
                }
            }
            let volume = palace_core::gpu::PortableDvrVolumeLevel::new_demand_resident(
                layer.dimensions,
                source_layer_world_box(layer.transform, [0; 3], layer.dimensions).0,
                source_layer_world_box(layer.transform, [0; 3], layer.dimensions).1,
                pages,
            )
            .ok_or("demand-driven scene volume is invalid")?;
            let mode = match selected.state.volume_mode {
                newvolim_scene::ChannelVolumeMode::Volume => {
                    palace_core::gpu::PortableDvrChannelMode::Volume
                }
                newvolim_scene::ChannelVolumeMode::Isosurface => {
                    palace_core::gpu::PortableDvrChannelMode::Isosurface
                }
            };
            scene_channels.push(
                palace_core::gpu::PortableDvrSceneChannel::with_residency(
                    volume,
                    scene.transfers[loop_index].clone(),
                    palace_core::gpu::PortableDvrSceneResidency::new(
                        layer.grid.chunk_shape_xyz(),
                        *tag,
                    )
                    .ok_or("residency tag is outside the portable key")?,
                )
                .with_scalar_encoding(palace_scalar_encoding(layer.scalar_type))
                .with_render_mode(mode, selected.state.isosurface_value)
                .with_chunk_range_skipping(chunk_range_skipping)
                .with_scene_to_source(scene_to_source_rows(layer.transform)?)
                .ok_or("demand scene channel has invalid rigid placement")?,
            );
            loop_index += 1;
        }
        scene_layers.push(
            palace_core::gpu::PortableDvrSceneLayer::new(scene_channels)
                .ok_or("demand-driven scene layer is invalid")?,
        );
    }
    let input = palace_core::gpu::PortableDvrSceneFrameInput::with_ray_table(
        scene.size.width,
        scene.size.height,
        scene_layers,
        scene.rays.clone(),
        scene.step,
        scene.opacity_reference,
    )
    .and_then(|input| {
        if scene.surface_events.is_empty() {
            Some(input)
        } else {
            input.with_surface_events(scene.surface_events.clone())
        }
    })
    .ok_or("demand-driven scene packet is not admitted")?;
    Ok((input, table))
}
