use crate::session::LocalSession;
/// A channel's transfer state as the webview sends it. The scene's own `ChannelState`
/// serializes snake_case; this is the camelCase wire form, converted here so the page and the
/// session never disagree on a field name.
pub use newvolim_protocol::ChannelStateInput;
use newvolim_scene::{ChannelState, ChannelWindow};

pub trait ChannelStateInputExt {
    fn into_state(self) -> Result<ChannelState, String>;
}

impl ChannelStateInputExt for ChannelStateInput {
    fn into_state(self) -> Result<ChannelState, String> {
        let isosurface_value = ((self.window_start + self.window_end) * 0.5) as f32;
        Ok(ChannelState {
            enabled: self.enabled,
            color_srgb: self.color_srgb,
            window: ChannelWindow::new(self.window_start, self.window_end)
                .map_err(|error| format!("channel window: {error:?}"))?,
            opacity: self.opacity,
            inverted: self.inverted,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value,
        })
    }
}
pub fn scene_opacity_reference(
    session: &LocalSession,
    extent_physical: [f32; 3],
) -> Result<f32, String> {
    Ok(portable_opacity_reference(extent_physical)? * session.depth_scale())
}

pub fn portable_opacity_reference(extent_physical: [f32; 3]) -> Result<f32, String> {
    let diagonal = extent_physical
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    (diagonal.is_finite() && diagonal > 0.0)
        .then_some(diagonal / 256.0)
        .ok_or_else(|| "layer has no measurable physical diagonal".to_owned())
}

/// Read and assemble whatever one layer's channel loop has planned so far, from that layer's
/// own dataset at its own level. Before anything is planned there is nothing to bind, so one
pub fn palace_transfer_from_channel_state(
    state: &newvolim_scene::ChannelState,
) -> Result<palace_core::gpu::PortableTransferFunction, String> {
    let lo = state.window.start as f32;
    let hi = state.window.end as f32;
    if !lo.is_finite() || !hi.is_finite() || hi <= lo {
        return Err("demand-driven scene transfer window is invalid".into());
    }
    let lut = (0..256)
        .map(|index| {
            let intensity = index as f32 / 255.0;
            let intensity = if state.inverted {
                1.0 - intensity
            } else {
                intensity
            };
            [
                state.color_srgb[0],
                state.color_srgb[1],
                state.color_srgb[2],
                (intensity * state.opacity * 255.0) as u8,
            ]
        })
        .collect();
    palace_core::gpu::PortableTransferFunction::new(lo, hi, lut)
        .ok_or_else(|| "demand-driven scene transfer is invalid".to_owned())
}
