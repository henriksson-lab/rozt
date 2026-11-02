use crate::render::validation::validate_render_extent;
use newvolim_portable::{routes::NativePortableDrawRequest, session::LocalSession};
use newvolim_protocol::{RenderView, ScenePlanParameters};

pub(crate) type ScenePlanParts = (
    NativePortableDrawRequest,
    Option<Vec<u32>>,
    Vec<(u64, usize)>,
    Vec<(u64, usize, f32)>,
);

pub(crate) fn validate_plan_authorities(
    session: &LocalSession,
    expected: &[newvolim_protocol::LayerSourceAuthority],
) -> Result<(), String> {
    let actual = session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
        .map(|layer| {
            Ok(newvolim_protocol::LayerSourceAuthority {
                layer_id: layer.layer_id,
                source: session
                    .source_identity(newvolim_scene::LayerId(layer.layer_id), session.timepoint())
                    .map_err(|error| error.to_string())?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    if actual == expected {
        Ok(())
    } else {
        Err("scene layer authority changed; refresh the dataset before planning".into())
    }
}

pub(crate) fn scene_plan_request(query: &ScenePlanParameters) -> Result<ScenePlanParts, String> {
    validate_render_extent(query.width, query.height, RenderView::Volume)?;
    let levels = query.levels.clone();
    let excluded_channels = query
        .excluded_channels
        .as_ref()
        .cloned()
        .unwrap_or_default();
    let isosurfaces = query.isosurfaces.as_ref().cloned().unwrap_or_default();
    if excluded_channels.len() > 1_024 {
        return Err("excludedChannels has more than 1024 entries".to_owned());
    }
    if isosurfaces.len() > 1_024 {
        return Err("isosurfaces has more than 1024 entries".to_owned());
    }
    if isosurfaces.iter().any(|(_, _, value)| !value.is_finite()) {
        return Err("isosurface values must be finite".to_owned());
    }
    Ok((
        NativePortableDrawRequest {
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: query.width,
            height: query.height,
            orbit_x: query.orbit_x,
            orbit_y: query.orbit_y,
            zoom: query.zoom,
            orientation: query.orientation,
            focus_xyz: query.focus_xyz,
        },
        levels,
        excluded_channels,
        isosurfaces,
    ))
}

pub(crate) fn apply_volume_overrides(
    session: &mut LocalSession,
    excluded: &[(u64, usize)],
    isosurfaces: &[(u64, usize, f32)],
) -> Result<(), String> {
    exclude_volume_channels(session, excluded)?;
    set_volume_isosurfaces(session, isosurfaces)
}

fn exclude_volume_channels(
    session: &mut LocalSession,
    excluded: &[(u64, usize)],
) -> Result<(), String> {
    for &(layer_id, source_index) in excluded {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("volume exclusion refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!(
                    "volume exclusion refers to absent channel {source_index} in layer {layer_id}"
                )
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: false,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("excluded channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn set_volume_isosurfaces(
    session: &mut LocalSession,
    isosurfaces: &[(u64, usize, f32)],
) -> Result<(), String> {
    for &(layer_id, source_index, isovalue) in isosurfaces {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("isosurface refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!("isosurface refers to absent channel {source_index} in layer {layer_id}")
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: channel.enabled,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("isosurface channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Isosurface,
                    isosurface_value: isovalue,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
