//! Apply saved annotation channels independently of the inference runtime.
use newvolim_portable::{render::transfer::ChannelStateInputExt, session::LocalSession};
use newvolim_protocol::{ChannelStateInput, SamWorkAreaImageRecipe};

pub(crate) fn apply_sam_image_recipe(
    session: &mut LocalSession,
    recipe: &SamWorkAreaImageRecipe,
) -> Result<(), String> {
    // Empty recipes predate durable work areas and retain the session snapshot for compatibility.
    if recipe.channels.is_empty() {
        return Ok(());
    }
    let layers = session.layer_channels();
    let visible_layers = layers
        .iter()
        .filter(|layer| {
            recipe
                .channels
                .iter()
                .any(|channel| channel.layer_id == layer.layer_id && channel.enabled)
        })
        .count();
    if visible_layers != 1 {
        return Err(format!(
            "SAM image recipes require exactly one visible image layer; found {visible_layers}"
        ));
    }
    for layer in layers {
        let configured = recipe
            .channels
            .iter()
            .filter(|channel| channel.layer_id == layer.layer_id)
            .collect::<Vec<_>>();
        let visible = configured.iter().any(|channel| channel.enabled);
        session
            .set_layer_visible(newvolim_scene::LayerId(layer.layer_id), visible)
            .map_err(|error| error.to_string())?;
        if !visible {
            continue;
        }
        // Enable desired channels before disabling others so changing the sole enabled channel
        // never transiently violates LocalSession's nonempty-channel invariant.
        for enabled in [true, false] {
            for channel in configured
                .iter()
                .filter(|channel| channel.enabled == enabled)
            {
                let index = layer
                    .channels
                    .iter()
                    .position(|candidate| candidate.source_index == channel.source_index)
                    .ok_or_else(|| {
                        format!(
                            "SAM image recipe channel {} is absent from layer {}",
                            channel.source_index, layer.layer_id
                        )
                    })?;
                session
                    .set_channel_state(
                        newvolim_scene::LayerId(layer.layer_id),
                        index,
                        ChannelStateInput {
                            enabled: channel.enabled,
                            color_srgb: channel.color_srgb,
                            window_start: channel.window[0],
                            window_end: channel.window[1],
                            opacity: channel.opacity,
                            inverted: channel.inverted,
                        }
                        .into_state()?,
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(())
}
