use super::super::{
    assess_storage, default_publication, portable_axis_aligned_transform, portable_dtype_width,
    ChannelState, ChannelSummary, ChannelWindow, HashMap, ImageInstanceDisplayState,
    LayerChannelSummary, LayerId, LayerRenderLimits, LayerTransform, LevelGeometry,
    LocalOmeZarrSource, LocalSession, PalaceNativeScalarChannel, SessionError, StorageBudget,
    VIRTUAL_SPATIAL_AXIS,
};

impl LocalSession {
    pub fn layer_channels(&self) -> Vec<LayerChannelSummary> {
        let transform = |value: LayerTransform| newvolim_protocol::LayerTransformValue {
            scale: value.scale,
            translation: value.translation,
            placement: value.placement,
        };
        self.scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| {
                let source = self.layer_datasets.get(&layer.id);
                let metadata = source.map(|source| &source.metadata);
                LayerChannelSummary {
                    layer_id: layer.id.0,
                    instance_id: source
                        .map(|source| source.instance_id.clone())
                        .unwrap_or_else(|| format!("image-{}", layer.id.0)),
                    dataset_id: source
                        .map(|source| source.dataset_id.clone())
                        .unwrap_or_default(),
                    publication: source
                        .map(|source| source.publication)
                        .unwrap_or_else(default_publication),
                    source_revision: source
                        .map(|source| source.source_revision.clone())
                        .unwrap_or_default(),
                    source_path: source
                        .map(|source| source.root.display().to_string())
                        .unwrap_or_default(),
                    name: layer.name.clone(),
                    visible: layer.visible && source.is_none_or(|source| source.time_visible),
                    transform: transform(layer.transform),
                    source_transform: source
                        .map(|source| source.source_transform)
                        .map(transform)
                        .unwrap_or_else(|| transform(layer.transform)),
                    storage: self.layer_storage_budget(layer.id).ok(),
                    channels: layer
                        .channels
                        .iter()
                        .enumerate()
                        .map(|(source_index, state)| ChannelSummary {
                            source_index,
                            label: metadata
                                .and_then(|metadata| metadata.omero.as_ref())
                                .and_then(|omero| omero.channels.get(source_index))
                                .and_then(|channel| channel.label.as_deref())
                                .map(str::trim)
                                .filter(|label| !label.is_empty())
                                .map(str::to_owned),
                            enabled: state.enabled,
                            color_srgb: state.color_srgb,
                            window_start: state.window.start,
                            window_end: state.window.end,
                            opacity: state.opacity,
                            inverted: state.inverted,
                        })
                        .collect(),
                }
            })
            .collect()
    }

    /// What one image layer's storage permits, from array metadata alone (no chunk is read):
    /// every pyramid level's shape and chunk (a shard counts as the chunk), judged against the
    /// GPU page and the 2D per-view decode budget. See [`crate::render_budget`].
    pub fn layer_storage_budget(&self, layer_id: LayerId) -> Result<StorageBudget, SessionError> {
        self.layer_storage(layer_id).map(|(_, budget)| budget)
    }

    /// [`Self::layer_storage_budget`] with the per-level geometry it was decided from, finest
    /// first, for a caller that words its own refusal (the 2D per-view guard).
    pub fn layer_storage(
        &self,
        layer_id: LayerId,
    ) -> Result<(Vec<LevelGeometry>, StorageBudget), SessionError> {
        let (root, metadata) = self.layer_dataset(layer_id)?;
        let level_count = metadata
            .multiscales
            .first()
            .map(|multiscale| multiscale.datasets.len())
            .unwrap_or(0);
        let sources = (0..level_count as u32)
            .map(|level| LocalOmeZarrSource::for_level(root, metadata, level))
            .collect::<Result<Vec<_>, _>>()?;
        let levels = sources
            .iter()
            .map(|source| LevelGeometry {
                shape_xyz: std::array::from_fn(|axis| source.spatial_shape(axis)),
                chunk_xyz: std::array::from_fn(|axis| source.spatial_chunk_shape(axis)),
            })
            .collect::<Vec<_>>();
        let level0 = sources
            .first()
            .ok_or_else(|| SessionError::LayerSource("dataset declares no levels".into()))?;
        let channels = self
            .scene
            .layer(layer_id)
            .map(|layer| {
                layer
                    .channels
                    .iter()
                    .filter(|channel| channel.enabled)
                    .count()
            })
            .unwrap_or(1);
        let budget = assess_storage(
            &levels,
            &level0.dtype,
            portable_dtype_width(&level0.dtype)? as u64,
            channels as u32,
        )
        .ok_or_else(|| SessionError::LayerSource("dataset declares no levels".into()))?;
        Ok((levels, budget))
    }

    /// The reason no 3D route can draw the visible layers, if there is one: some layer's chunks
    /// exceed a GPU page at every level. Every route would fail on it, so callers report this
    /// instead of trying them in turn.
    pub fn three_d_unrenderable(&self) -> Option<String> {
        let requests = self
            .local_layer_render_requests(LayerRenderLimits::new(4, 4))
            .ok()?;
        let several = requests.len() > 1;
        requests.iter().find_map(|request| {
            let error = self
                .layer_storage_budget(request.layer.layer_id)
                .ok()?
                .three_d_error?;
            Some(if several {
                let name = self
                    .scene
                    .layer(request.layer.layer_id)
                    .map(|layer| layer.name.clone())
                    .unwrap_or_default();
                format!("{error} (layer {name})")
            } else {
                error
            })
        })
    }

    /// Show or hide one image layer. A hidden layer leaves every render plan (and with it the
    /// 3D storage refusal); with every image layer hidden the 3D routes draw an empty frame of
    /// the same camera geometry and the 2D routes draw blank slices, so overlays (annotations,
    /// detections) are shown on their own.
    pub fn set_layer_visible(
        &mut self,
        layer_id: LayerId,
        visible: bool,
    ) -> Result<(), SessionError> {
        let layer = self.scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        layer.visible = visible;
        Ok(())
    }

    /// Remove one added image instance. The primary image is the coordinate/navigation anchor
    /// and cannot be removed from its own dataset session.
    pub fn remove_image_layer(&mut self, layer_id: LayerId) -> Result<(), SessionError> {
        if layer_id == LayerId(0) {
            return Err(SessionError::LayerSource(
                "the primary image cannot be removed from its dataset session".into(),
            ));
        }
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        self.scene.remove_layer(layer_id);
        self.layer_sources.remove(&layer_id);
        self.layer_datasets.remove(&layer_id);
        Ok(())
    }

    /// Move an image one position in image compositing order. Non-image scene overlays retain
    /// their own ordering and identity.
    pub fn move_image_layer(
        &mut self,
        layer_id: LayerId,
        direction: i8,
    ) -> Result<(), SessionError> {
        if !matches!(direction, -1 | 1) {
            return Err(SessionError::LayerSource(
                "image layer direction must be -1 or 1".into(),
            ));
        }
        let images = self
            .scene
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
            self.scene
                .swap_layers(layer_id, images[other])
                .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        }
        Ok(())
    }

    /// Apply a presentation translation while preserving the dataset's authored scale. The
    /// source transform remains in the summary, making Reset exact and preventing cumulative
    /// rounding drift.
    pub fn set_image_layer_translation(
        &mut self,
        layer_id: LayerId,
        translation: [f64; 3],
    ) -> Result<(), SessionError> {
        let layer = self.scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        layer.transform = LayerTransform::new(layer.transform.scale, translation)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        Ok(())
    }

    /// Apply proper physical placement after the immutable source calibration.
    /// Unlike the legacy translation setter, this never rewrites the authored origin.
    pub fn set_image_layer_placement(
        &mut self,
        layer_id: LayerId,
        placement: newvolim_scene::RigidPlacement,
    ) -> Result<(), SessionError> {
        let placement = placement.validated().map_err(SessionError::LayerSource)?;
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let authored = self
            .layer_datasets
            .get(&layer_id)
            .map(|s| s.source_transform)
            .unwrap_or(layer.transform);
        let transformed = authored
            .with_placement(placement)
            .map_err(|e| SessionError::LayerSource(e.to_string()))?;
        self.scene
            .layer_mut(layer_id)
            .expect("validated image layer")
            .transform = transformed;
        Ok(())
    }

    /// Whether any image layer is visible with at least one enabled channel: when none is,
    /// renderers draw overlays alone. A layer whose channels are all disabled contributes
    /// nothing to a render plan, so it counts as hidden here.
    pub fn has_visible_image_layer(&self) -> bool {
        self.scene.layers().iter().any(|layer| {
            layer.kind == newvolim_scene::LayerKind::Image
                && layer.visible
                && self
                    .layer_datasets
                    .get(&layer.id)
                    .is_none_or(|dataset| dataset.time_visible)
                && layer.channels.iter().any(|channel| channel.enabled)
        })
    }

    /// The narrow scene shape Palace's native scalar-volume raycaster can reproduce without
    /// flattening ROZT scene semantics. The server uses this as a capability check, never as a
    /// heuristic fallback. Up to four volume channels (and one timepoint) may come from multiple
    /// image roots with independent proper-rigid placements; Palace samples them in one physical
    /// ray march rather than blending completed images. Their source pyramids must still have the
    /// same geometry so one conservative LOD can be selected across all sources. A lone channel
    /// may instead be an isosurface.
    pub fn palace_native_scalar_channels(&self) -> Option<Vec<PalaceNativeScalarChannel>> {
        let images = self.scene.layers().iter().filter(|layer| {
            layer.kind == newvolim_scene::LayerKind::Image
                && layer.visible
                && self
                    .layer_datasets
                    .get(&layer.id)
                    .is_none_or(|dataset| dataset.time_visible)
                && layer.channels.iter().any(|channel| channel.enabled)
        });
        // Palace fits its camera around a zero-origin physical box. The scene renderer instead
        // carries authored NGFF origins and applies placement afterwards. Express the selected
        // source in the reference image's zero-origin camera frame so those two conventions are
        // exactly equivalent without resampling any voxels.
        let reference_translation = self.portable_level_transform(0).ok()?.translation;
        let mut selected = Vec::new();
        let mut geometry = None;
        for layer in images {
            let dataset = self.layer_datasets.get(&layer.id)?;
            let source = self.layer_sources.get(&layer.id)?;
            if source.spatial_axes_xyz.contains(&VIRTUAL_SPATIAL_AXIS) {
                return None;
            }
            let scalar_axes = [source.channel_axis, source.time_axis]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            let remaining = (0..source.axes.len() as u32)
                .filter(|axis| !scalar_axes.contains(axis))
                .collect::<Vec<_>>();
            if scalar_axes.len() + 3 != source.axes.len()
                || scalar_axes.iter().any(|axis| {
                    source
                        .spatial_axes_xyz
                        .iter()
                        .any(|spatial| spatial == axis)
                })
                || remaining
                    != [
                        source.spatial_axes_xyz[2],
                        source.spatial_axes_xyz[1],
                        source.spatial_axes_xyz[0],
                    ]
            {
                return None;
            }
            let placed_source_origin = layer
                .transform
                .placement
                .transform_point(layer.transform.translation);
            let placement = newvolim_scene::RigidPlacement::new(
                layer.transform.placement.rotation_xyzw,
                std::array::from_fn(|axis| {
                    placed_source_origin[axis] - reference_translation[axis]
                }),
            )
            .ok()?;
            let source_shape: [u64; 3] = std::array::from_fn(|axis| source.spatial_shape(axis));
            let source_geometry = (source_shape, dataset.metadata.multiscales.clone());
            if geometry
                .as_ref()
                .is_some_and(|existing| existing != &source_geometry)
            {
                return None;
            }
            geometry = Some(source_geometry);
            for (source_index, channel) in layer
                .channels
                .iter()
                .enumerate()
                .filter(|(_, channel)| channel.enabled)
            {
                selected.push(PalaceNativeScalarChannel {
                    root: dataset.root.clone(),
                    source_index: source_index.try_into().ok()?,
                    channel: channel.clone(),
                    placement,
                    source_revision: dataset.source_revision.clone(),
                    opacity_reference_scale: self.depth_scale.get(),
                    timepoint: source.timepoint,
                    channel_axis: source.channel_axis,
                    time_axis: source.time_axis,
                    spatial_axes_xyz: source.spatial_axes_xyz,
                });
                if selected.len() > 4 {
                    return None;
                }
            }
        }
        if selected.is_empty()
            || (selected.len() >= 2
                && selected.iter().any(|channel| {
                    channel.channel.volume_mode != newvolim_scene::ChannelVolumeMode::Volume
                }))
        {
            return None;
        }
        Some(selected)
    }

    pub fn palace_native_scalar_channel(&self) -> Option<PalaceNativeScalarChannel> {
        let mut channels = self.palace_native_scalar_channels()?;
        (channels.len() == 1).then(|| channels.remove(0))
    }

    /// Replace one channel's transfer state. The next render plan reads the scene, so every
    /// route — demand-driven, static, orthogonal — picks the change up on its next frame.
    ///
    /// Every channel of a layer may be disabled. A layer with no enabled channel is dropped
    /// from the render plan exactly like a hidden layer, and `has_visible_image_layer` counts
    /// it as hidden, so with nothing left to draw every route takes its empty-frame/blank-slice
    /// path instead of keeping the last channel on screen.
    pub fn set_channel_state(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        state: ChannelState,
    ) -> Result<(), SessionError> {
        self.set_channel_state_inner(layer_id, channel, state, true)
    }

    /// Replace channel state for a display-neutral source manifest. Raw 2D clients composite
    /// channels in repeated WebGL draw calls and therefore do not share Palace's four-channel
    /// binding limit. This remains crate-private so ordinary renderer state cannot bypass the
    /// volume admission contract.
    pub(crate) fn set_source_manifest_channel_state(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        state: ChannelState,
    ) -> Result<(), SessionError> {
        self.set_channel_state_inner(layer_id, channel, state, false)
    }

    pub(super) fn set_channel_state_inner(
        &mut self,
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
        let enabled_elsewhere = self
            .scene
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
        if enforce_renderer_limit && state.enabled && enabled_elsewhere >= 4 {
            return Err(SessionError::LayerSource(
                "four image channels are already enabled; disable one before enabling another"
                    .into(),
            ));
        }
        let layer = self.scene.layer_mut(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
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

    /// Atomically replace the complete display state of every loaded image instance.
    ///
    /// Bookmarks can exchange enabled channels between images. Applying those channels one at a
    /// time would transiently exceed the four-page renderer bound and could leave half a scene
    /// applied after an error. This validates the complete, identity-keyed request and commits a
    /// session clone only after every visibility, placement and channel edit succeeds.
    pub fn apply_image_display_states(
        &mut self,
        states: &[ImageInstanceDisplayState],
    ) -> Result<(), SessionError> {
        let image_layers = self
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        if states.len() != image_layers.len() {
            return Err(SessionError::LayerSource(format!(
                "display state names {} image instances, but the scene has {}",
                states.len(),
                image_layers.len()
            )));
        }
        let by_instance = image_layers
            .iter()
            .map(|layer_id| {
                self.layer_datasets
                    .get(layer_id)
                    .map(|source| (source.instance_id.as_str(), *layer_id))
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "image layer {} has no source identity",
                            layer_id.0
                        ))
                    })
            })
            .collect::<Result<HashMap<_, _>, _>>()?;
        let mut seen = std::collections::HashSet::new();
        let mut enabled = 0_usize;
        for state in states {
            if state.instance_id.trim().is_empty() || !seen.insert(state.instance_id.as_str()) {
                return Err(SessionError::LayerSource(format!(
                    "duplicate or empty image instance ID `{}`",
                    state.instance_id
                )));
            }
            let layer_id = by_instance.get(state.instance_id.as_str()).ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "scene has no image instance `{}`",
                    state.instance_id
                ))
            })?;
            let layer = self
                .scene
                .layer(*layer_id)
                .expect("indexed image layer exists");
            if state.channels.len() != layer.channels.len() {
                return Err(SessionError::LayerSource(format!(
                    "image instance `{}` has {} channels, not {}",
                    state.instance_id,
                    layer.channels.len(),
                    state.channels.len()
                )));
            }
            let mut channel_indexes = std::collections::HashSet::new();
            for channel in &state.channels {
                if channel.source_index >= layer.channels.len()
                    || !channel_indexes.insert(channel.source_index)
                {
                    return Err(SessionError::LayerSource(format!(
                        "image instance `{}` has a duplicate or invalid channel index {}",
                        state.instance_id, channel.source_index
                    )));
                }
                ChannelWindow::new(channel.window[0], channel.window[1]).map_err(|error| {
                    SessionError::LayerSource(format!("channel window: {error:?}"))
                })?;
                if !channel.opacity.is_finite() || !(0.0..=1.0).contains(&channel.opacity) {
                    return Err(SessionError::LayerSource(format!(
                        "channel opacity {} is outside [0, 1]",
                        channel.opacity
                    )));
                }
                enabled += usize::from(channel.enabled);
            }
        }
        if seen.len() != by_instance.len() {
            return Err(SessionError::LayerSource(
                "display state does not name every loaded image instance".into(),
            ));
        }
        if enabled > 4 {
            return Err(SessionError::LayerSource(format!(
                "display state enables {enabled} image channels; at most four fit the renderer"
            )));
        }

        let mut next = self.clone();
        // Disable first so exchanging channels across images never observes a transient fifth.
        for layer_id in &image_layers {
            let channel_count = next
                .scene
                .layer(*layer_id)
                .expect("validated image layer exists")
                .channels
                .len();
            for index in 0..channel_count {
                let mut channel = next
                    .scene
                    .layer(*layer_id)
                    .expect("validated image layer exists")
                    .channels[index]
                    .clone();
                channel.enabled = false;
                next.set_channel_state(*layer_id, index, channel)?;
            }
        }
        for state in states {
            let layer_id = *by_instance
                .get(state.instance_id.as_str())
                .expect("validated instance exists");
            next.set_layer_visible(layer_id, state.visible)?;
            if let Some(placement) = state.placement {
                next.set_image_layer_placement(layer_id, placement)?;
            } else {
                next.set_image_layer_translation(layer_id, state.translation_xyz)?;
            }
            for desired in &state.channels {
                let mut channel = next
                    .scene
                    .layer(layer_id)
                    .expect("validated image layer exists")
                    .channels[desired.source_index]
                    .clone();
                channel.enabled = desired.enabled;
                channel.color_srgb = desired.color_srgb;
                channel.window = ChannelWindow::new(desired.window[0], desired.window[1])
                    .expect("window was validated");
                channel.opacity = desired.opacity;
                channel.inverted = desired.inverted;
                next.set_channel_state(layer_id, desired.source_index, channel)?;
            }
        }
        *self = next;
        Ok(())
    }

    /// Retain exactly one image channel and render it as an isosurface.  This is used by the
    /// landmark picker so its first-opacity depth means the selected scientific surface rather
    /// than whichever translucent channel happened to accumulate first in the display recipe.
    pub fn retain_isosurface_target(
        &mut self,
        layer_id: LayerId,
        channel: usize,
        value: f32,
    ) -> Result<(), SessionError> {
        if !value.is_finite() {
            return Err(SessionError::LayerSource(
                "isosurface value must be finite".into(),
            ));
        }
        let mut found = false;
        let image_layers = self
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        for id in image_layers {
            let layer = self.scene.layer_mut(id).expect("image layer still exists");
            layer.visible = layer.id == layer_id;
            for (index, state) in layer.channels.iter_mut().enumerate() {
                let target = layer.id == layer_id && index == channel;
                state.enabled = target;
                if target {
                    state.volume_mode = newvolim_scene::ChannelVolumeMode::Isosurface;
                    state.isosurface_value = value;
                    state.opacity = 1.0;
                    found = true;
                }
            }
        }
        if found {
            Ok(())
        } else {
            Err(SessionError::LayerSource(format!(
                "scene has no image layer {} channel {channel}",
                layer_id.0
            )))
        }
    }

    /// Clamp an untrusted UI/IPC crosshair to the opened level-zero array. This keeps the
    /// desktop and remote render paths aligned: pane clicks select a voxel, while direct IPC
    /// callers cannot turn an oversized coordinate into an invalid slice request.
    pub fn clamp_crosshair_xyz(&self, requested: [u32; 3]) -> Result<[u32; 3], SessionError> {
        let shape = self.voxel_shape_xyz.ok_or_else(|| {
            SessionError::Annotation(
                "opened OME-Zarr dataset has no usable level-zero X/Y/Z array shape".into(),
            )
        })?;
        let clamp_axis = |axis: usize| {
            let maximum = shape[axis].checked_sub(1).ok_or_else(|| {
                SessionError::Annotation("level-zero array has an empty spatial axis".into())
            })?;
            u32::try_from(u64::from(requested[axis]).min(maximum)).map_err(|_| {
                SessionError::Annotation(
                    "level-zero array extent cannot be represented by the slice API".into(),
                )
            })
        };
        Ok([clamp_axis(0)?, clamp_axis(1)?, clamp_axis(2)?])
    }

    /// Physical horizontal-to-vertical aspect ratios for the linked XY, XZ, and YZ panes.
    /// A non-axis-aligned or incomplete NGFF transform deliberately falls back to square pixels:
    /// the legacy Palace slice route remains usable while the portable route is restricted to
    /// its explicitly axis-aligned admission contract.
    pub fn orthogonal_physical_aspect_ratios(&self) -> [f64; 3] {
        let Some(multiscale) = self
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.multiscales.first())
        else {
            return [1.0; 3];
        };
        let Ok(transform) = portable_axis_aligned_transform(multiscale, 0) else {
            return [1.0; 3];
        };
        let spacing = transform.scale.map(f64::abs);
        let Some(shape) = self.voxel_shape_xyz else {
            return [1.0; 3];
        };
        let ratio = |horizontal: usize, vertical: usize| {
            let horizontal_extent = spacing[horizontal] * shape[horizontal] as f64;
            let vertical_extent = spacing[vertical] * shape[vertical] as f64;
            (horizontal_extent.is_finite()
                && vertical_extent.is_finite()
                && horizontal_extent > 0.0
                && vertical_extent > 0.0)
                .then_some(horizontal_extent / vertical_extent)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(1.0)
        };
        [ratio(0, 1), ratio(0, 2), ratio(1, 2)]
    }
}
