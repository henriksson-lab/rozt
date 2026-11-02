use crate::contracts::PortableChannelTransfer;
use newvolim_scene::ChannelState;
use std::{collections::BTreeMap, fmt};

/// A scientific frame semantic which must be consumed exactly once by a renderer or compositor.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CompositionSemantic {
    ProjectedAnnotations,
    WorldAnnotations,
    MarkerPoints,
    MarkerSegments,
    MaskVolumes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompositionOwner {
    None,
    Backend,
    FinalCompositor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompositionDepthMode {
    Projected,
    DepthTested,
    IntegratedVolume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompositionEntry {
    pub semantic: CompositionSemantic,
    pub owner: CompositionOwner,
    pub depth_mode: CompositionDepthMode,
}

/// Immutable ownership contract for a rendered frame. Construction rejects duplicate semantic
/// groups, making ambiguous double ownership unrepresentable before execution starts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CompositionPlan {
    entries: Vec<CompositionEntry>,
}

impl CompositionPlan {
    pub fn new(
        entries: impl IntoIterator<Item = CompositionEntry>,
    ) -> Result<Self, CompositionError> {
        let mut unique = BTreeMap::new();
        for entry in entries {
            if entry.owner == CompositionOwner::None {
                continue;
            }
            if unique.insert(entry.semantic, entry).is_some() {
                return Err(CompositionError::PlannedMultipleTimes(entry.semantic));
            }
        }
        Ok(Self {
            entries: unique.into_values().collect(),
        })
    }

    pub fn entries(&self) -> &[CompositionEntry] {
        &self.entries
    }

    pub fn verify(&self, executed: &ExecutedComposition) -> Result<(), CompositionError> {
        let expected = self
            .entries
            .iter()
            .map(|entry| (entry.semantic, entry.owner))
            .collect::<BTreeMap<_, _>>();
        for (semantic, owners) in &executed.consumed {
            let Some(owner) = expected.get(semantic) else {
                return Err(CompositionError::Unexpected(*semantic));
            };
            if owners.len() != 1 {
                return Err(CompositionError::ConsumedMultipleTimes(*semantic));
            }
            if owners[0] != *owner {
                return Err(CompositionError::WrongOwner {
                    semantic: *semantic,
                    expected: *owner,
                    actual: owners[0],
                });
            }
        }
        for semantic in expected.keys() {
            if !executed.consumed.contains_key(semantic) {
                return Err(CompositionError::Missing(*semantic));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExecutedComposition {
    consumed: BTreeMap<CompositionSemantic, Vec<CompositionOwner>>,
}

impl ExecutedComposition {
    pub fn consumed(&mut self, semantic: CompositionSemantic, owner: CompositionOwner) {
        self.consumed.entry(semantic).or_default().push(owner);
    }

    pub fn is_consumed(&self, semantic: CompositionSemantic) -> bool {
        self.consumed.contains_key(&semantic)
    }

    pub fn consumers(&self, semantic: CompositionSemantic) -> &[CompositionOwner] {
        self.consumed.get(&semantic).map_or(&[], Vec::as_slice)
    }

    pub fn semantics(&self) -> impl Iterator<Item = CompositionSemantic> + '_ {
        self.consumed.keys().copied()
    }

    pub fn extend(&mut self, other: ExecutedComposition) {
        for (semantic, owners) in other.consumed {
            self.consumed.entry(semantic).or_default().extend(owners);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompositionError {
    PlannedMultipleTimes(CompositionSemantic),
    Missing(CompositionSemantic),
    Unexpected(CompositionSemantic),
    ConsumedMultipleTimes(CompositionSemantic),
    WrongOwner {
        semantic: CompositionSemantic,
        expected: CompositionOwner,
        actual: CompositionOwner,
    },
}

impl std::fmt::Display for CompositionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for CompositionError {}

/// Compose scalar image-channel samples into premultiplied linear-light RGBA. Disabled channels
/// contribute nothing; enabled channels use their declared native-unit display window and sRGB
/// colour before additive composition. This is the backend-neutral transfer-function contract
/// for future bounded multi-channel frame requests.
pub fn composite_additive_channels(channels: &[(ChannelState, f64)]) -> [f32; 4] {
    let mut output = [0.0; 4];
    for (channel, sample) in channels {
        if !channel.enabled || !sample.is_finite() {
            continue;
        }
        let density = if channel.window.start == channel.window.end {
            (*sample >= channel.window.end) as u8 as f32
        } else {
            ((*sample - channel.window.start) / (channel.window.end - channel.window.start))
                .clamp(0.0, 1.0) as f32
        };
        let density = if channel.inverted {
            1.0 - density
        } else {
            density
        };
        let alpha = density * channel.opacity;
        for (component, srgb) in output[..3].iter_mut().zip(channel.color_srgb) {
            *component += srgb_to_linear(srgb) * alpha;
        }
        output[3] = (output[3] + alpha).min(1.0);
    }
    output
}

/// Compose ordered image-layer samples in premultiplied linear light. Each inner slice is one
/// layer's channels; later slices are drawn over earlier slices, matching [`Scene`] ordering.
/// A mismatch is rejected rather than silently pairing a sample with the wrong C page.
pub fn composite_ordered_layers(
    layers: &[(&[ChannelState], &[f64])],
) -> Result<[f32; 4], LayerCompositeError> {
    let mut output = [0.0; 4];
    for (layer_index, (channels, samples)) in layers.iter().enumerate() {
        if channels.len() != samples.len() {
            return Err(LayerCompositeError::ChannelSampleCount {
                layer_index,
                channels: channels.len(),
                samples: samples.len(),
            });
        }
        let layer = composite_additive_channels(
            &channels
                .iter()
                .cloned()
                .zip(samples.iter().copied())
                .collect::<Vec<_>>(),
        );
        let remaining = 1.0 - layer[3];
        output = [
            layer[0] + output[0] * remaining,
            layer[1] + output[1] * remaining,
            layer[2] + output[2] * remaining,
            layer[3] + output[3] * remaining,
        ];
    }
    Ok(output)
}

/// Compose admitted portable scene samples using the same ordered premultiplied-linear rule as
/// [`composite_ordered_layers`], but directly from GPU-facing channel transfers. This is the
/// CPU oracle for native scene shader composition.
pub fn composite_portable_scene_samples(
    layers: &[(&[PortableChannelTransfer], &[f64])],
) -> Result<[f32; 4], LayerCompositeError> {
    let mut output = [0.0; 4];
    for (layer_index, (channels, samples)) in layers.iter().enumerate() {
        if channels.len() != samples.len() {
            return Err(LayerCompositeError::ChannelSampleCount {
                layer_index,
                channels: channels.len(),
                samples: samples.len(),
            });
        }
        let mut layer = [0.0; 4];
        for (channel, sample) in channels.iter().zip(*samples) {
            if !sample.is_finite() {
                continue;
            }
            let intensity = if channel.window_start == channel.window_end {
                (*sample >= channel.window_end) as u8 as f32
            } else {
                ((*sample - channel.window_start) / (channel.window_end - channel.window_start))
                    .clamp(0.0, 1.0) as f32
            };
            let intensity = if channel.inverted {
                1.0 - intensity
            } else {
                intensity
            };
            let alpha = intensity * channel.opacity;
            for (component, srgb) in layer[..3].iter_mut().zip(channel.color_srgb) {
                *component += srgb_to_linear(srgb) * alpha;
            }
            layer[3] = (layer[3] + alpha).min(1.0);
        }
        let remaining = 1.0 - layer[3];
        output = [
            layer[0] + output[0] * remaining,
            layer[1] + output[1] * remaining,
            layer[2] + output[2] * remaining,
            layer[3] + output[3] * remaining,
        ];
    }
    Ok(output)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayerCompositeError {
    ChannelSampleCount {
        layer_index: usize,
        channels: usize,
        samples: usize,
    },
}

impl fmt::Display for LayerCompositeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChannelSampleCount {
                layer_index,
                channels,
                samples,
            } => write!(
                formatter,
                "layer {layer_index} has {channels} channels but {samples} samples"
            ),
        }
    }
}

impl std::error::Error for LayerCompositeError {}

fn srgb_to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}
