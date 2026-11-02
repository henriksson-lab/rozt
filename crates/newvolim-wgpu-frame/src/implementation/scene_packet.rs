use super::common::{
    pack_page_location, srgb_to_linear, PortableSceneGpuPacket, MAX_PORTABLE_SCENE_CHANNELS,
    MAX_PORTABLE_SCENE_RAY_STEPS, PAGE_COUNT, PAGE_WORDS,
};
use newvolim_render::{
    NativePortableSceneCameraDrawInput, NativePortableSceneInput, PortableAnnotationPrimitive,
    PortableScalarType,
};

pub(super) fn portable_scene_f32_bits(value: f64, field: &str) -> Result<u32, String> {
    let narrowed = value as f32;
    if !narrowed.is_finite() {
        return Err(format!(
            "portable scene {field} is outside the native f32 range"
        ));
    }
    Ok(narrowed.to_bits())
}

/// Fixed 128-byte layer records for the future native scene raymarch shader. The record is kept
/// separate from the current one-volume frame uniform so scene page ownership cannot be inferred
/// from a channel's ordinal position.
pub fn pack_portable_scene_layers(scene: &NativePortableSceneInput) -> Result<[u32; 128], String> {
    if scene.layers.len() > PAGE_COUNT as usize {
        return Err("portable scene exceeds four layer records".into());
    }
    let mut packed = [0_u32; 128];
    let mut channel_table_offset = 0_u32;
    for (index, layer) in scene.layers.iter().enumerate() {
        if layer.scalar_type != PortableScalarType::Uint16 {
            return Err("native portable scene currently accepts uint16 layers only".into());
        }
        if layer.channels.is_empty() || layer.channels.len() > PAGE_COUNT as usize {
            return Err("portable scene layer has an unsupported channel count".into());
        }
        let voxel_origin = layer
            .voxel_origin_xyz
            .map(u32::try_from)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "portable scene voxel origin exceeds GPU record range".to_owned())?;
        let base = index * 32;
        packed[base..base + 8].copy_from_slice(&[
            layer.dimensions_xyz[0],
            layer.dimensions_xyz[1],
            layer.dimensions_xyz[2],
            layer.channels.len() as u32,
            voxel_origin[0],
            voxel_origin[1],
            voxel_origin[2],
            channel_table_offset,
        ]);
        packed[base + 8..base + 14].copy_from_slice(&[
            portable_scene_f32_bits(layer.transform.scale[0], "layer scale")?,
            portable_scene_f32_bits(layer.transform.scale[1], "layer scale")?,
            portable_scene_f32_bits(layer.transform.scale[2], "layer scale")?,
            portable_scene_f32_bits(layer.transform.translation[0], "layer translation")?,
            portable_scene_f32_bits(layer.transform.translation[1], "layer translation")?,
            portable_scene_f32_bits(layer.transform.translation[2], "layer translation")?,
        ]);
        let inverse = layer.transform.placement.inverse()?;
        let matrix = inverse.rotation_matrix();
        for row in 0..3 {
            for column in 0..4 {
                let value = if column < 3 {
                    matrix[row][column]
                } else {
                    inverse.translation_xyz[row]
                };
                packed[base + 16 + row * 4 + column] =
                    portable_scene_f32_bits(value, "inverse rigid placement")?;
            }
        }
        channel_table_offset = channel_table_offset
            .checked_add(layer.channels.len() as u32)
            .ok_or_else(|| "portable scene channel table offset overflows u32".to_owned())?;
    }
    Ok(packed)
}

/// Fixed eight-word records for the channel table referenced by [`pack_portable_scene_layers`].
/// Page ranges stay absolute in the common four-page pool, while colour is narrowed once to
/// linear `f32` for the native shader. Page counts need only three bits in the four-page pool;
/// bit 31 is the explicit inverted-transfer flag, preserving the established record stride.
pub fn pack_portable_scene_channels(
    scene: &NativePortableSceneInput,
) -> Result<[u32; MAX_PORTABLE_SCENE_CHANNELS * 8], String> {
    let mut packed = [0_u32; MAX_PORTABLE_SCENE_CHANNELS * 8];
    let mut record = 0_usize;
    for layer in &scene.layers {
        for channel in &layer.channels {
            if record == MAX_PORTABLE_SCENE_CHANNELS {
                return Err("portable scene exceeds its channel record capacity".into());
            }
            let transfer = channel.transfer;
            if !transfer.opacity.is_finite() || !(0.0..=1.0).contains(&transfer.opacity) {
                return Err("portable scene channel has invalid opacity".into());
            }
            let base = record * 8;
            packed[base..base + 8].copy_from_slice(&[
                channel.page_offset,
                channel.page_count | if transfer.inverted { 1 << 31 } else { 0 },
                portable_scene_f32_bits(transfer.window_start, "channel window")?,
                portable_scene_f32_bits(transfer.window_end, "channel window")?,
                transfer.opacity.to_bits(),
                srgb_to_linear(f32::from(transfer.color_srgb[0]) / 255.0).to_bits(),
                srgb_to_linear(f32::from(transfer.color_srgb[1]) / 255.0).to_bits(),
                srgb_to_linear(f32::from(transfer.color_srgb[2]) / 255.0).to_bits(),
            ]);
            record += 1;
        }
    }
    Ok(packed)
}

/// Compute the finite physical-world interval that each camera ray needs to march through the
/// admitted scene. A miss is represented by an empty `[0, -1]` interval; it is explicit in the
/// GPU upload and never mistaken for a zero-distance hit.
pub fn portable_scene_ray_ranges(
    input: &NativePortableSceneCameraDrawInput,
) -> Result<Vec<[f32; 2]>, String> {
    let step = input.draw.scene.world_ray_step();
    if !step.is_finite() || step <= 0.0 {
        return Err("portable scene has an invalid physical ray step".into());
    }
    input
        .rays
        .iter()
        .map(|ray| {
            let interval = input
                .draw
                .scene
                .layers
                .iter()
                .filter_map(|layer| layer.world_ray_interval(*ray))
                .fold(None, |union: Option<(f64, f64)>, (near, far)| {
                    Some(match union {
                        Some((old_near, old_far)) => (old_near.min(near), old_far.max(far)),
                        None => (near, far),
                    })
                });
            let Some((near, far)) = interval else {
                return Ok([0.0, -1.0]);
            };
            let steps = ((far - near) / step).ceil();
            if !steps.is_finite() || steps > f64::from(MAX_PORTABLE_SCENE_RAY_STEPS) {
                return Err(format!(
                    "portable scene ray requires {steps} steps; limit is {MAX_PORTABLE_SCENE_RAY_STEPS}"
                ));
            }
            Ok([
                f32::from_bits(portable_scene_f32_bits(near, "ray interval")?),
                f32::from_bits(portable_scene_f32_bits(far, "ray interval")?),
            ])
        })
        .collect()
}

/// Build the common scene GPU packet: an eight-word header followed by four layer records and
/// sixteen channel records, a flat page-table for every channel's XYZ logical words, and one
/// eight-word world-ray/range record per output pixel.
pub fn prepare_portable_scene_gpu_packet(
    input: &NativePortableSceneCameraDrawInput,
) -> Result<PortableSceneGpuPacket, String> {
    let layer_records = pack_portable_scene_layers(&input.draw.scene)?;
    let channel_records = pack_portable_scene_channels(&input.draw.scene)?;
    let ranges = portable_scene_ray_ranges(input)?;
    let mut config = [0_u32; 264];
    config[..5].copy_from_slice(&[
        input.draw.extent_pixels[0],
        input.draw.extent_pixels[1],
        input.draw.scene.layers.len() as u32,
        portable_scene_f32_bits(input.draw.scene.world_ray_step(), "ray step")?,
        u32::try_from(input.draw.annotation_words.len() / PortableAnnotationPrimitive::WORDS)
            .map_err(|_| "portable scene annotation count overflows u32")?,
    ]);
    config[8..136].copy_from_slice(&layer_records);
    config[136..264].copy_from_slice(&channel_records);
    let mut page_table = Vec::new();
    for layer in &input.draw.scene.layers {
        let words = layer
            .dimensions_xyz
            .iter()
            .try_fold(1_usize, |total, &dimension| {
                total.checked_mul(dimension as usize)
            })
            .ok_or_else(|| "portable scene dimensions overflow page table".to_owned())?;
        for channel in &layer.channels {
            let first = usize::try_from(channel.page_offset)
                .map_err(|_| "portable scene page offset exceeds usize")?
                .checked_mul(PAGE_WORDS)
                .ok_or_else(|| "portable scene page offset overflows".to_owned())?;
            if first
                .checked_add(words)
                .is_none_or(|end| end > PAGE_WORDS * PAGE_COUNT as usize)
            {
                return Err("portable scene channel exceeds static page pool".into());
            }
            page_table.extend((0..words).map(|index| pack_page_location(first + index)));
        }
    }
    let mut rays = input.draw.annotation_words.clone();
    rays.reserve(input.rays.len() * 8);
    for (ray, range) in input.rays.iter().zip(ranges) {
        for value in ray
            .origin_world
            .into_iter()
            .chain(ray.direction_world)
            .chain(range.map(f64::from))
        {
            rays.push(portable_scene_f32_bits(value, "camera ray")?);
        }
    }
    Ok(PortableSceneGpuPacket {
        config,
        page_table,
        rays,
    })
}
