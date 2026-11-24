use std::collections::HashMap;

use newvolim_io::{select_timeline_index, TimeSelectionPolicy};
use newvolim_scene::{ChannelState, ChannelWindow, LayerId, LayerTransform, Scene};

use super::{CachePublicationProof, LayerDataset, SessionError};
use crate::session::{
    cache::PackedPageKey,
    open::{scene_time_in_layer_units, LocalOmeZarrSource},
};

/// Image-layer scene state with one mutation and timeline lifetime.
///
/// A layer's scene entry, admitted array source, immutable dataset identity, and selected
/// acquisition must change together. Keeping them under one owner prevents routes from updating
/// a visual layer while leaving its source/cache identity or physical time selection stale.
#[derive(Clone, Debug, Default)]
pub(in crate::session) struct LayerSceneState {
    pub(in crate::session) sources: HashMap<LayerId, LocalOmeZarrSource>,
    pub(in crate::session) datasets: HashMap<LayerId, LayerDataset>,
    /// Physical time in the primary image's declared unit. Every image layer maps this value
    /// through its own acquisition timeline.
    pub(in crate::session) scene_time: f64,
    pub(in crate::session) time_selection_policy: TimeSelectionPolicy,
    /// Monotonic within this scene. Removed instances never donate identity to later instances.
    pub(in crate::session) next_layer_id: u64,
}

impl LayerSceneState {
    pub(in crate::session) fn packed_page_key(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<PackedPageKey>, SessionError> {
        let source = self.sources.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("image layer {} has no admitted source", layer_id.0))
        })?;
        let dataset = self.datasets.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "image layer {} has no dataset identity",
                layer_id.0
            ))
        })?;
        if dataset.dataset_id.is_empty() || dataset.source_revision.is_empty() {
            return Err(SessionError::LayerSource(format!(
                "image layer {} lacks immutable dataset/source identity",
                layer_id.0
            )));
        }
        if dataset.cache_publication != CachePublicationProof::PinnedPublication {
            return Ok(None);
        }
        Ok(Some(PackedPageKey {
            root: dataset.root.clone(),
            layer_id: layer_id.0,
            instance_id: dataset.instance_id.clone(),
            dataset_id: dataset.dataset_id.clone(),
            publication: dataset.publication.get(),
            source_revision: dataset.source_revision.clone(),
            array_path: source.array_path.clone(),
            dtype: source.dtype.clone(),
            level,
            timepoint: source.timepoint,
            channel,
        }))
    }

    pub(in crate::session) fn source_identity(
        &self,
        layer_id: LayerId,
        timepoint: u32,
    ) -> Result<newvolim_protocol::SourceIdentity, SessionError> {
        let source = self.datasets.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
        })?;
        Ok(newvolim_protocol::SourceIdentity {
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(source.dataset_id.clone())
                .map_err(|message| SessionError::LayerSource(message.to_owned()))?,
            publication: source.publication,
            source_revision: source.source_revision.clone(),
            layer_instance: source.instance_id.clone(),
            timepoint,
        })
    }
    pub(in crate::session) fn reset_for_dataset(&mut self) {
        self.sources.clear();
        self.datasets.clear();
        self.scene_time = 0.0;
        self.next_layer_id = 0;
    }

    pub(in crate::session) fn set_layer_visible(
        &mut self,
        scene: &mut Scene,
        layer_id: LayerId,
        visible: bool,
    ) -> Result<(), SessionError> {
        let layer = Self::image_layer_mut(scene, layer_id)?;
        layer.visible = visible;
        Ok(())
    }

    pub(in crate::session) fn remove_image_layer(
        &mut self,
        scene: &mut Scene,
        layer_id: LayerId,
    ) -> Result<(), SessionError> {
        if layer_id == LayerId(0) {
            return Err(SessionError::LayerSource(
                "the primary image cannot be removed from its dataset session".into(),
            ));
        }
        Self::image_layer(scene, layer_id)?;
        scene.remove_layer(layer_id);
        self.sources.remove(&layer_id);
        self.datasets.remove(&layer_id);
        Ok(())
    }

    pub(in crate::session) fn move_image_layer(
        &mut self,
        scene: &mut Scene,
        layer_id: LayerId,
        direction: i8,
    ) -> Result<(), SessionError> {
        if !matches!(direction, -1 | 1) {
            return Err(SessionError::LayerSource(
                "image layer direction must be -1 or 1".into(),
            ));
        }
        let images = scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        let index = images
            .iter()
            .position(|id| *id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
            })?;
        let other = if direction < 0 {
            index.checked_sub(1)
        } else {
            (index + 1 < images.len()).then_some(index + 1)
        };
        if let Some(other) = other {
            scene
                .swap_layers(layer_id, images[other])
                .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        }
        Ok(())
    }

    pub(in crate::session) fn set_image_layer_translation(
        &mut self,
        scene: &mut Scene,
        layer_id: LayerId,
        translation: [f64; 3],
    ) -> Result<(), SessionError> {
        let layer = Self::image_layer_mut(scene, layer_id)?;
        layer.transform = LayerTransform::new(layer.transform.scale, translation)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        Ok(())
    }

    pub(in crate::session) fn set_image_layer_placement(
        &mut self,
        scene: &mut Scene,
        layer_id: LayerId,
        placement: newvolim_scene::RigidPlacement,
    ) -> Result<(), SessionError> {
        let placement = placement.validated().map_err(SessionError::LayerSource)?;
        let layer = Self::image_layer(scene, layer_id)?;
        let authored = self
            .datasets
            .get(&layer_id)
            .map(|source| source.source_transform)
            .unwrap_or(layer.transform);
        let transformed = authored
            .with_placement(placement)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        Self::image_layer_mut(scene, layer_id)?.transform = transformed;
        Ok(())
    }

    pub(in crate::session) fn has_visible_image_layer(&self, scene: &Scene) -> bool {
        scene.layers().iter().any(|layer| {
            layer.kind == newvolim_scene::LayerKind::Image
                && layer.visible
                && self
                    .datasets
                    .get(&layer.id)
                    .is_none_or(|dataset| dataset.time_visible)
                && layer.channels.iter().any(|channel| channel.enabled)
        })
    }

    pub(in crate::session) fn set_channel_state(
        &mut self,
        scene: &mut Scene,
        layer_id: LayerId,
        channel: usize,
        state: ChannelState,
        enforce_renderer_limit: bool,
    ) -> Result<(), SessionError> {
        ChannelWindow::new(state.window.start, state.window.end)
            .map_err(|error| SessionError::LayerSource(format!("channel window: {error:?}")))?;
        if !state.opacity.is_finite() || !(0.0..=1.0).contains(&state.opacity) {
            return Err(SessionError::LayerSource(format!(
                "channel opacity {} is outside [0, 1]",
                state.opacity
            )));
        }
        let enabled_elsewhere = scene
            .layers()
            .iter()
            .flat_map(|layer| {
                layer
                    .channels
                    .iter()
                    .enumerate()
                    .map(move |(index, state)| (layer.id, index, state))
            })
            .filter(|(id, index, current)| {
                !(*id == layer_id && *index == channel) && current.enabled
            })
            .count();
        if enforce_renderer_limit
            && state.enabled
            && enabled_elsewhere >= newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS
        {
            return Err(SessionError::LayerSource(format!(
                "{} image channels are already enabled; disable one before enabling another",
                newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS
            )));
        }
        let layer = Self::image_layer_mut(scene, layer_id)?;
        if channel >= layer.channels.len() {
            return Err(SessionError::LayerSource(format!(
                "layer {} has {} channels, so channel {channel} does not exist",
                layer_id.0,
                layer.channels.len()
            )));
        }
        layer.channels[channel] = state;
        Ok(())
    }

    pub(in crate::session) fn timepoint_count(&self) -> u32 {
        self.datasets
            .get(&LayerId(0))
            .and_then(|dataset| u32::try_from(dataset.timeline.len()).ok())
            .unwrap_or(1)
            .max(1)
    }

    pub(in crate::session) fn timepoint(&self) -> u32 {
        self.sources
            .get(&LayerId(0))
            .map_or(0, |source| source.timepoint)
    }

    pub(in crate::session) fn set_timepoint(&mut self, timepoint: u32) -> Result<(), SessionError> {
        let primary = self.datasets.get(&LayerId(0)).ok_or_else(|| {
            SessionError::LayerSource("primary image layer is not prepared".into())
        })?;
        let index = usize::try_from(timepoint).map_err(|_| {
            SessionError::LayerSource("timepoint does not fit this platform".into())
        })?;
        let scene_time = *primary.timeline.get(index).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "timepoint {timepoint} is outside primary extent {}",
                primary.timeline.len()
            ))
        })?;
        let primary_unit = primary.time_unit.clone();
        self.scene_time = scene_time;
        let ids = self.datasets.keys().copied().collect::<Vec<_>>();
        for id in ids {
            let (selection, has_time_axis) = {
                let dataset = &self.datasets[&id];
                let layer_time = scene_time_in_layer_units(
                    scene_time,
                    primary_unit.as_deref(),
                    dataset.time_unit.as_deref(),
                )?;
                (
                    select_timeline_index(
                        &dataset.timeline,
                        layer_time,
                        self.time_selection_policy,
                    ),
                    self.sources
                        .get(&id)
                        .is_some_and(|source| source.time_axis.is_some()),
                )
            };
            if let Some(dataset) = self.datasets.get_mut(&id) {
                dataset.time_visible = selection.is_some() || !has_time_axis;
            }
            if has_time_axis {
                if let Some(index) = selection {
                    self.sources
                        .get_mut(&id)
                        .expect("layer source exists")
                        .timepoint = u32::try_from(index).map_err(|_| {
                        SessionError::LayerSource("selected time index exceeds u32".into())
                    })?;
                }
            }
        }
        Ok(())
    }

    pub(in crate::session) fn set_time_selection_policy(
        &mut self,
        policy: TimeSelectionPolicy,
    ) -> Result<(), SessionError> {
        self.time_selection_policy = policy;
        self.set_timepoint(self.timepoint())
    }

    fn image_layer(
        scene: &Scene,
        layer_id: LayerId,
    ) -> Result<&newvolim_scene::Layer, SessionError> {
        let layer = scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        Ok(layer)
    }

    fn image_layer_mut(
        scene: &mut Scene,
        layer_id: LayerId,
    ) -> Result<&mut newvolim_scene::Layer, SessionError> {
        let layer = scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        Ok(layer)
    }
}
