//! Pure analysis-image display reconciliation, independent of Leptos presentation.

use newvolim_protocol::{ChannelSummary, LayerChannelSummary};
use std::collections::HashMap;

fn channel_key(channel: &ChannelSummary) -> Option<String> {
    channel
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_lowercase)
}

pub(in crate::app) fn default_windows(
    layers: &[LayerChannelSummary],
) -> HashMap<(u64, usize), [f64; 2]> {
    layers
        .iter()
        .flat_map(|layer| {
            layer.channels.iter().map(move |channel| {
                (
                    (layer.layer_id, channel.source_index),
                    [channel.window_start, channel.window_end],
                )
            })
        })
        .collect()
}

/// Carry an Analysis pane's display recipe to a different dataset without assuming that channel
/// indices have the same meaning. Named channels are matched by name. Index fallback is limited
/// to corresponding layers where at least one side is unnamed.
pub(in crate::app) fn preserve_analysis_display(
    previous: &[LayerChannelSummary],
    previous_windows: &HashMap<(u64, usize), [f64; 2]>,
    mut next: Vec<LayerChannelSummary>,
) -> (Vec<LayerChannelSummary>, HashMap<(u64, usize), [f64; 2]>) {
    let mut next_windows = default_windows(&next);
    let next_layer_count = next.len();
    for (next_layer_index, next_layer) in next.iter_mut().enumerate() {
        let previous_layer = previous
            .iter()
            .find(|layer| layer.name == next_layer.name)
            .or_else(|| {
                (previous.len() == 1 && next_layer_count == 1)
                    .then(|| previous.first())
                    .flatten()
            })
            .or_else(|| {
                previous
                    .get(next_layer_index)
                    .filter(|_| next_layer.name.is_empty())
            });
        if let Some(previous_layer) = previous_layer {
            next_layer.visible = previous_layer.visible;
        }
        for next_channel in &mut next_layer.channels {
            let named_match = channel_key(next_channel).and_then(|key| {
                let mut matches = previous.iter().flat_map(|layer| {
                    layer
                        .channels
                        .iter()
                        .filter(|channel| channel_key(channel).as_deref() == Some(&key))
                        .map(move |channel| (layer, channel))
                });
                let found = matches.next()?;
                matches.next().is_none().then_some(found)
            });
            let index_match = previous_layer.and_then(|layer| {
                layer
                    .channels
                    .iter()
                    .find(|channel| channel.source_index == next_channel.source_index)
                    .filter(|channel| {
                        channel_key(next_channel).is_none() || channel_key(channel).is_none()
                    })
                    .map(|channel| (layer, channel))
            });
            let Some((old_layer, old_channel)) = named_match.or(index_match) else {
                continue;
            };
            next_channel.enabled = old_channel.enabled;
            next_channel.color_srgb = old_channel.color_srgb;
            next_channel.opacity = old_channel.opacity;
            next_channel.inverted = old_channel.inverted;
            let window = previous_windows
                .get(&(old_layer.layer_id, old_channel.source_index))
                .copied()
                .unwrap_or([old_channel.window_start, old_channel.window_end]);
            next_channel.window_start = window[0];
            next_channel.window_end = window[1];
            next_windows.insert((next_layer.layer_id, next_channel.source_index), window);
        }
    }
    (next, next_windows)
}
