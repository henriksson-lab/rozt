use super::{
    annotation_overlay, assemble_portable_xyz_tiles, assess_storage, blockflow_dtype,
    chunk_address, default_publication, fs, image_layer_for_dataset, layer_timeline,
    level_transform, linear_chunk_index, native_chunk_scalar, native_chunk_words,
    native_layer_descriptors, portable_axis_aligned_transform, portable_dimensions_xyz,
    portable_dtype_width, portable_native_bytes_xyz, portable_scalar_type, portable_words_xyz,
    read_array_info, read_array_region, read_dataset_metadata, scene_time_in_layer_units,
    scene_unit_conversion, select_timeline_index, Annotation, AnnotationDocument,
    AnnotationGeometry, AnnotationId, AnnotationOverlay, Arc, ArrayPolicy, AtomicU64, ChannelState,
    ChannelSummary, ChannelWindow, CoordinateTransformation, DatasetMetadata, DatasetPixels,
    DepthScale, HashMap, HashSet, ImageInstanceDisplayState, ImageLayerRenderRequest,
    LayerChannelSummary, LayerDataset, LayerId, LayerRenderLimits, LayerRenderPlan, LayerTransform,
    LevelGeometry, LoadedLocalChunk, LocalArrayFetcher, LocalLayerChunkPlan,
    LocalLayerRenderRequest, LocalOmeZarrSource, MetadataError, Mutex, NativeChunkScalar,
    NativeLayerDescriptor, NativePortableFrameInput, NativePortableSceneInput,
    NativePortableVolumeInput, Ordering, OverlayPrimitive, OverlayStyle, PalaceNativeScalarChannel,
    PalacePhysicalRay, Path, PathBuf, PickRay, PinnedDatasetVersion, PortableChannelTransfer,
    PortablePageSubmission, PortablePageUpload, PortableRendererContext, PortableScalarType,
    PortableSceneLayerInput, PortableVolumeChannel, QuPathAnnotation, QuPathGeometry, Region,
    Scene, SelectedChannel, SessionError, SessionPageCache, SessionSummary, SpatialChunkRegion,
    StorageBudget, TimeSelectionPolicy, ANNOTATION_DOCUMENT_VERSION, MAX_ANNOTATION_VERTICES,
    VIRTUAL_SPATIAL_AXIS,
};

#[derive(Clone, Debug, Default)]
pub struct LocalSession {
    pub(super) dataset_root: Option<PathBuf>,
    pub(super) metadata: Option<DatasetMetadata>,
    pub(super) voxel_shape_xyz: Option<[u64; 3]>,
    pub(super) scene: Scene,
    pub(super) layer_sources: HashMap<LayerId, LocalOmeZarrSource>,
    /// The dataset each image layer reads. The first layer reads the opened dataset; layers
    /// added with [`LocalSession::add_portable_image_layer`] read their own. Every per-layer
    /// resolution — level sources, transforms, spacings, chunk reads — goes through this map,
    /// so a layer never silently reads the opened dataset's arrays.
    pub(super) layer_datasets: HashMap<LayerId, LayerDataset>,
    /// Physical time in the primary image's declared unit. Every image layer
    /// maps this value through its own acquisition timeline.
    pub(super) scene_time: f64,
    pub(super) time_selection_policy: TimeSelectionPolicy,
    /// Monotonic within this scene. A removed image instance never donates its identity to a
    /// later instance, so delayed replies and saved state cannot target the wrong image.
    pub(super) next_layer_id: u64,
    pub(super) next_annotation_id: u64,
    /// Scene annotation IDs originating from typed landmarks. Their semantic survives the
    /// QuPath-to-render conversion here so presentation may keep them visibly selectable
    /// without changing their stored coordinates or the sizing of ordinary annotations.
    // These maps belong to the immutable annotation revision, not to camera/display state.
    // A render clones `LocalSession` for isolation; keeping them behind `Arc` makes that clone
    // constant-time even for graphs expanded into tens of thousands of scene annotations.
    pub(super) landmark_annotation_ids: Arc<HashSet<AnnotationId>>,
    pub(super) graph_volume_modes: Arc<HashMap<AnnotationId, bool>>,
    pub(super) source_annotation_ids: Arc<HashMap<AnnotationId, u64>>,
    pub(super) instance_annotation_owners:
        Arc<HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner>>,
    /// Camera-independent expanded geometry. Cloning a session shares this immutable packet;
    /// annotation edits replace it atomically in that clone. Camera motion must never repeat
    /// polygon triangulation or graph path expansion.
    pub(super) annotation_overlays: Arc<Vec<AnnotationOverlay>>,
    pub(super) world_graph_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
    pub(super) portable_world_annotations:
        Option<palace_core::gpu::world_annotation::WorldAnnotationPacket>,
    pub(super) defer_portable_annotation_fusion: bool,
    pub(super) prepared_scene_overlay:
        Option<Arc<palace_core::gpu::scene_overlay::SceneOverlayPacket>>,
    pub(super) portable_renderer: PortableRendererContext,
    pub(super) depth_scale: DepthScale,
    /// Native decoded source chunks shared process-wide with Blockflow consumers. Portable words
    /// are derived only at the renderer boundary; source precision and channel identity remain
    /// available to model jobs.
    pub(super) pixels: DatasetPixels,
    /// Finished page packing for a channel's exact chunk plan. Pages are immutable and their
    /// scalar storage is shared across frames, while each frame keeps its own camera and LUT.
    pub(super) packed_pages: Arc<Mutex<SessionPageCache>>,
}

impl LocalSession {
    pub fn with_dataset_pixels(pixels: DatasetPixels) -> Self {
        Self {
            pixels,
            ..Self::default()
        }
    }

    pub fn with_dataset_pixels_and_renderer(
        pixels: DatasetPixels,
        portable_renderer: PortableRendererContext,
    ) -> Self {
        Self {
            pixels,
            portable_renderer,
            ..Self::default()
        }
    }

    pub fn dataset_pixels(&self) -> DatasetPixels {
        self.pixels.clone()
    }

    /// Complete immutable source identity for cache and chunk-request boundaries.  Layer IDs are
    /// scene-local and may be reused after a tab rebuild, so the authored instance ID and pinned
    /// publication are both part of the identity.
    pub fn source_identity(
        &self,
        layer_id: LayerId,
        timepoint: u32,
    ) -> Result<newvolim_protocol::SourceIdentity, SessionError> {
        let source = self.layer_datasets.get(&layer_id).ok_or_else(|| {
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

    /// One WGPU device shared by every portable route of this server context.
    ///
    /// Acquisition is expensive, and the demand loop re-renders until it converges, so acquiring
    /// per call multiplied that cost by the number of passes — and an annotated frame paid it
    /// again for the composite.
    ///
    /// The device is deliberately owned by a dropped application context, not by a process-wide
    /// static. A static is never dropped, which leaves the graphics driver's background threads alive at
    /// `exit()`; on this host that faults in the driver's `[vkps] Update` thread on roughly a
    /// third of runs. A twenty-line probe confirmed the cause directly: dropping a device before
    /// exit crashed 0/20 times, leaking one crashed 8/20. Application-context ownership shares
    /// the device across tabs and datasets while guaranteeing it is destroyed before the process
    /// tears down.
    ///
    /// A failed acquisition is cached as a failure rather than retried. An eligible adapter does
    /// not normally appear part-way through a session, and retrying per frame would pay the full
    /// acquisition cost on every frame of exactly the host that most needs its CPU fallback to be
    /// cheap.
    pub fn portable_device(&self) -> Option<&(wgpu::Device, wgpu::Queue)> {
        self.portable_renderer.device()
    }

    pub fn portable_recorder(&self) -> Option<&palace_wgpu::WgpuRuntimeRecorder> {
        self.portable_renderer.recorder()
    }

    pub fn portable_gpu_total_ms(&self) -> f64 {
        self.portable_recorder()
            .map_or(0.0, palace_wgpu::WgpuRuntimeRecorder::scene_gpu_total_ms)
    }

    pub fn portable_host_phase_totals(&self) -> palace_wgpu::SceneHostPhaseSnapshot {
        self.portable_recorder().map_or_else(
            palace_wgpu::SceneHostPhaseSnapshot::default,
            palace_wgpu::WgpuRuntimeRecorder::scene_host_phase_totals,
        )
    }
}

impl LocalSession {
    /// Explicitly prepare one level-zero image layer for the bounded native portable recorder.
    /// Opening metadata alone never grants a renderer a source binding; the UI calls this once
    /// the user elects the local native route.
    pub fn prepare_default_portable_image_layer(
        &mut self,
    ) -> Result<LocalOmeZarrSource, SessionError> {
        self.prepare_portable_image_layer_at_level(0)
    }

    /// Admit the default image layer at a chosen pyramid level.
    ///
    /// Both the source array and the physical transform follow the level, because NGFF declares
    /// coordinate transformations per dataset: admitting a coarser array while keeping level
    /// zero's transform would render it at the wrong physical extent.
    pub fn prepare_portable_image_layer_at_level(
        &mut self,
        level: u32,
    ) -> Result<LocalOmeZarrSource, SessionError> {
        if !self.scene.layers().is_empty() {
            return Err(SessionError::LayerSource(
                "default portable layer can only be prepared for an empty scene".into(),
            ));
        }
        let root = self.dataset_root.clone().ok_or_else(|| {
            SessionError::LayerSource(
                "open a local OME-Zarr dataset before preparing a layer".into(),
            )
        })?;
        let metadata = self.metadata.clone().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let layer_id = LayerId(0);
        let (layer, source) =
            image_layer_for_dataset(layer_id, "OME-Zarr level 0", &root, &metadata, level)?;
        let (timeline, time_unit) = layer_timeline(&root, &metadata, &source)?;
        self.scene_time = timeline.first().copied().unwrap_or(0.0);
        let source_transform = layer.transform;
        self.scene
            .insert_layer(layer)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        self.layer_sources.insert(layer_id, source.clone());
        self.layer_datasets.insert(
            layer_id,
            LayerDataset {
                root,
                metadata,
                instance_id: "primary".into(),
                dataset_id: String::new(),
                publication: default_publication(),
                source_revision: String::new(),
                source_transform,
                scene_unit_scale: [1.; 3],
                timeline,
                time_unit,
                time_visible: true,
            },
        );
        self.next_layer_id = 1;
        Ok(source)
    }

    /// Bind registry identity after the configured dataset has been resolved by the host.
    pub fn bind_image_layer_identity(
        &mut self,
        layer_id: LayerId,
        dataset_id: impl Into<String>,
        source_revision: impl Into<String>,
    ) -> Result<(), SessionError> {
        self.bind_image_layer_source_identity(
            layer_id,
            dataset_id,
            default_publication(),
            source_revision,
        )
    }

    pub fn bind_image_layer_source_identity(
        &mut self,
        layer_id: LayerId,
        dataset_id: impl Into<String>,
        publication: PinnedDatasetVersion,
        source_revision: impl Into<String>,
    ) -> Result<(), SessionError> {
        let source = self.layer_datasets.get_mut(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
        })?;
        source.dataset_id = dataset_id.into();
        source.publication = publication;
        source.source_revision = source_revision.into();
        Ok(())
    }

    /// Add a second (or later) image layer that reads its **own** OME-Zarr dataset, composited
    /// in scene order over the layers before it. The layer is built exactly as the default
    /// layer is — level zero, `omero` channels and windows — and bound to its own root and
    /// metadata, so the demand route plans, reads and renders it from that dataset. The four
    /// static page bindings are shared by every enabled channel of every layer, so a layer that
    /// would take the scene past four is refused before it enters the scene.
    pub fn add_portable_image_layer(
        &mut self,
        root: impl AsRef<Path>,
    ) -> Result<LayerId, SessionError> {
        self.add_portable_image_layer_with_identity(root, String::new(), String::new())
    }

    pub fn add_portable_image_layer_with_identity(
        &mut self,
        root: impl AsRef<Path>,
        dataset_id: String,
        source_revision: String,
    ) -> Result<LayerId, SessionError> {
        self.add_portable_image_layer_instance(root, dataset_id, source_revision, String::new())
    }

    pub fn add_portable_image_layer_instance(
        &mut self,
        root: impl AsRef<Path>,
        dataset_id: String,
        source_revision: String,
        requested_instance_id: String,
    ) -> Result<LayerId, SessionError> {
        self.add_portable_image_layer_instance_with_publication(
            root,
            dataset_id,
            default_publication(),
            source_revision,
            requested_instance_id,
        )
    }

    pub fn add_portable_image_layer_instance_with_publication(
        &mut self,
        root: impl AsRef<Path>,
        dataset_id: String,
        publication: PinnedDatasetVersion,
        source_revision: String,
        requested_instance_id: String,
    ) -> Result<LayerId, SessionError> {
        if self.dataset_root.is_none() {
            return Err(SessionError::LayerSource(
                "open a local OME-Zarr dataset before adding a layer".into(),
            ));
        }
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|error| SessionError::Metadata(MetadataError::Io(error)))?;
        if !root.is_dir() {
            return Err(SessionError::NotDirectory(root));
        }
        let metadata = read_dataset_metadata(&root)?;
        let layer_id = LayerId(self.next_layer_id.max(1));
        let instance_id = if requested_instance_id.trim().is_empty() {
            format!("image-{}", layer_id.0)
        } else {
            requested_instance_id.trim().to_owned()
        };
        if self
            .layer_datasets
            .values()
            .any(|source| source.instance_id == instance_id)
        {
            return Err(SessionError::LayerSource(format!(
                "image instance ID `{instance_id}` is already loaded"
            )));
        }
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "OME-Zarr layer".to_owned());
        let (mut layer, mut source) = image_layer_for_dataset(layer_id, name, &root, &metadata, 0)?;
        let (timeline, time_unit) = layer_timeline(&root, &metadata, &source)?;
        let reference_time_unit = self
            .layer_datasets
            .get(&LayerId(0))
            .and_then(|dataset| dataset.time_unit.as_deref());
        let layer_time =
            scene_time_in_layer_units(self.scene_time, reference_time_unit, time_unit.as_deref())?;
        if source.time_axis.is_some() {
            source.timepoint =
                select_timeline_index(&timeline, layer_time, self.time_selection_policy)
                    .and_then(|index| u32::try_from(index).ok())
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "scene time {} has no acquisition under {:?}",
                            self.scene_time, self.time_selection_policy
                        ))
                    })?;
        }
        let reference = self
            .metadata
            .as_ref()
            .ok_or_else(|| SessionError::LayerSource("missing reference metadata".into()))?;
        let scene_unit_scale = scene_unit_conversion(reference, &metadata)?;
        layer.transform.scale =
            std::array::from_fn(|d| layer.transform.scale[d] * scene_unit_scale[d]);
        layer.transform.translation =
            std::array::from_fn(|d| layer.transform.translation[d] * scene_unit_scale[d]);
        let source_transform = layer.transform;
        let enabled_channels = self
            .scene
            .layers()
            .iter()
            .flat_map(|layer| layer.channels.iter())
            .filter(|channel| channel.enabled)
            .count();
        let mut remaining = 4_usize.saturating_sub(enabled_channels);
        for channel in &mut layer.channels {
            if channel.enabled {
                channel.enabled = remaining > 0;
                remaining = remaining.saturating_sub(1);
            }
        }
        self.scene
            .insert_layer(layer)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        self.layer_sources.insert(layer_id, source);
        self.layer_datasets.insert(
            layer_id,
            LayerDataset {
                root,
                metadata,
                instance_id,
                dataset_id,
                publication,
                source_revision,
                source_transform,
                scene_unit_scale,
                timeline,
                time_unit,
                time_visible: true,
            },
        );
        self.next_layer_id = layer_id
            .0
            .checked_add(1)
            .ok_or_else(|| SessionError::LayerSource("image layer IDs exhausted".into()))?;
        Ok(layer_id)
    }

    /// The dataset an image layer reads: its own when it was added with its own root, else the
    /// opened dataset.
    pub(super) fn layer_dataset(
        &self,
        layer_id: LayerId,
    ) -> Result<(&Path, &DatasetMetadata), SessionError> {
        if let Some(dataset) = self.layer_datasets.get(&layer_id) {
            return Ok((&dataset.root, &dataset.metadata));
        }
        let root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before rendering".into())
        })?;
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        Ok((root, metadata))
    }
    pub fn open_local_omezarr(
        &mut self,
        root: impl AsRef<Path>,
    ) -> Result<SessionSummary, SessionError> {
        // Canonicalization makes the persisted/displayed path unambiguous and rejects dangling
        // paths before parsing untrusted metadata.
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|error| SessionError::Metadata(MetadataError::Io(error)))?;
        if !root.is_dir() {
            return Err(SessionError::NotDirectory(root));
        }
        let metadata = read_dataset_metadata(&root)?;
        let voxel_shape_xyz = metadata
            .multiscales
            .first()
            .and_then(|multiscale| {
                multiscale
                    .datasets
                    .first()
                    .map(|dataset| (multiscale, dataset))
            })
            .and_then(|(multiscale, dataset)| {
                read_array_info(&root, &dataset.path)
                    .ok()
                    .and_then(|array| {
                        let axis = |name| {
                            multiscale
                                .axes
                                .iter()
                                .position(|axis| axis.name.eq_ignore_ascii_case(name))
                        };
                        Some([
                            array.shape.get(axis("x")?)?.to_owned(),
                            array.shape.get(axis("y")?)?.to_owned(),
                            axis("z")
                                .and_then(|index| array.shape.get(index).copied())
                                .unwrap_or(1),
                        ])
                    })
            });
        // The process cache uses canonical store and array identities, so reopening another
        // dataset cannot alias old source chunks. Renderer-specific packed pages still reset.
        self.packed_pages = Arc::new(Mutex::new(SessionPageCache::default()));
        self.layer_sources.clear();
        self.layer_datasets.clear();
        self.dataset_root = Some(root);
        self.metadata = Some(metadata);
        self.voxel_shape_xyz = voxel_shape_xyz;
        // Physical annotation coordinates are meaningful only for the dataset that supplied
        // their NGFF transform. Never carry them into a newly opened root.
        self.scene = Scene::default();
        self.annotation_overlays = Arc::new(Vec::new());
        self.world_graph_annotations = None;
        self.portable_world_annotations = None;
        self.prepared_scene_overlay = None;
        self.next_annotation_id = 0;
        Ok(self.summary())
    }

    pub fn summary(&self) -> SessionSummary {
        self.summary_with_shape(self.voxel_shape_xyz)
    }

    pub(super) fn summary_with_shape(&self, voxel_shape_xyz: Option<[u64; 3]>) -> SessionSummary {
        let metadata = self.metadata.as_ref();
        SessionSummary {
            dataset_root: self
                .dataset_root
                .as_ref()
                .map(|path| path.display().to_string()),
            multiscale_count: metadata.map_or(0, |value| value.multiscales.len()),
            channel_count: metadata.map_or(0, |value| {
                value.omero.as_ref().map_or(0, |omero| omero.channels.len())
            }),
            // Opening metadata alone is not a completed render or streamed frame. The separate
            // render commands provide Palace readback, so do not use this flag as a renderer
            // capability probe.
            renderer_connected: false,
            voxel_shape_xyz,
        }
    }

    pub fn dataset_root(&self) -> Option<PathBuf> {
        self.dataset_root.clone()
    }

    /// Every store this session reads: the opened dataset and each added layer's own root.
    pub fn dataset_roots(&self) -> Vec<PathBuf> {
        self.dataset_root
            .iter()
            .cloned()
            .chain(
                self.layer_datasets
                    .values()
                    .map(|dataset| dataset.root.clone()),
            )
            .collect()
    }

    /// Every image layer's channels, in scene order, for the transfer-function panel.
    /// The scene's see-through depth multiplier (1 by default).
    pub fn depth_scale(&self) -> f32 {
        self.depth_scale.get()
    }

    /// Number of timepoints in the base image. A dataset without a T axis has one timepoint.
    pub fn timepoint_count(&self) -> u32 {
        self.layer_datasets
            .get(&LayerId(0))
            .and_then(|dataset| u32::try_from(dataset.timeline.len()).ok())
            .unwrap_or(1)
            .max(1)
    }

    pub fn timepoint(&self) -> u32 {
        self.layer_sources
            .get(&LayerId(0))
            .map_or(0, |source| source.timepoint)
    }

    /// Select a primary-image acquisition. Every other time-varying layer is
    /// selected by physical scene time, never by reusing this array index.
    pub fn set_timepoint(&mut self, timepoint: u32) -> Result<(), SessionError> {
        let primary = self.layer_datasets.get(&LayerId(0)).ok_or_else(|| {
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
        let ids = self.layer_datasets.keys().copied().collect::<Vec<_>>();
        for id in ids {
            let (selection, has_time_axis) = {
                let dataset = &self.layer_datasets[&id];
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
                    self.layer_sources
                        .get(&id)
                        .is_some_and(|source| source.time_axis.is_some()),
                )
            };
            if let Some(dataset) = self.layer_datasets.get_mut(&id) {
                dataset.time_visible = selection.is_some() || !has_time_axis;
            }
            if has_time_axis {
                if let Some(index) = selection {
                    self.layer_sources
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

    pub fn set_time_selection_policy(
        &mut self,
        policy: TimeSelectionPolicy,
    ) -> Result<(), SessionError> {
        self.time_selection_policy = policy;
        let current = self.timepoint();
        self.set_timepoint(current)
    }

    pub fn time_selection_policy(&self) -> TimeSelectionPolicy {
        self.time_selection_policy
    }

    /// Finest-level spatial calibration in XYZ order and the declared unit of each axis.
    pub fn spatial_calibration(&self) -> Result<([f64; 3], [Option<String>; 3]), SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let transform = portable_axis_aligned_transform(multiscale, 0)?;
        let units = std::array::from_fn(|output_axis| {
            let name = ["x", "y", "z"][output_axis];
            multiscale
                .axes
                .iter()
                .find(|axis| axis.name.eq_ignore_ascii_case(name))
                .and_then(|axis| axis.unit.clone())
        });
        let spacing = std::array::from_fn(|axis| {
            if units[axis].is_some()
                || multiscale
                    .axes
                    .iter()
                    .any(|candidate| candidate.name.eq_ignore_ascii_case(["x", "y", "z"][axis]))
            {
                transform.scale[axis].abs()
            } else {
                1.0
            }
        });
        Ok((spacing, units))
    }

    pub fn set_depth_scale(&mut self, scale: f32) -> Result<(), SessionError> {
        self.depth_scale = DepthScale::new(scale).ok_or_else(|| {
            SessionError::LayerSource(format!(
                "depth scale {scale} is outside {}..={}",
                DepthScale::MIN,
                DepthScale::MAX
            ))
        })?;
        Ok(())
    }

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

    pub fn annotations(&self) -> &[Annotation] {
        self.scene.annotations()
    }

    pub fn annotation_overlays(&self) -> &[AnnotationOverlay] {
        &self.annotation_overlays
    }

    pub fn world_graph_annotations(&self) -> Option<&palace_frame::NativeWorldAnnotationPacket> {
        self.world_graph_annotations.as_ref()
    }

    /// Whether any annotation still needs camera-dependent CPU projection. Trace-graph points
    /// and segments live in `world_graph_annotations` and are projected/clipped by the GPU.
    pub fn has_projected_annotation_fallback(&self) -> bool {
        self.annotations()
            .iter()
            .any(|annotation| self.graph_volume_mode(annotation.id).is_none())
    }

    /// Copy a revision-keyed, already validated annotation binding without rebuilding geometry.
    /// Image layers and camera/display state remain owned by `self`; only the annotation lane and
    /// its derived immutable packets are shared.
    pub fn install_prepared_annotation_binding(&mut self, prepared: &LocalSession) {
        self.scene
            .replace_annotations_shared(prepared.scene.shared_annotations());
        self.next_annotation_id = prepared.next_annotation_id;
        self.landmark_annotation_ids = prepared.landmark_annotation_ids.clone();
        self.graph_volume_modes = prepared.graph_volume_modes.clone();
        self.source_annotation_ids = prepared.source_annotation_ids.clone();
        self.instance_annotation_owners = prepared.instance_annotation_owners.clone();
        self.annotation_overlays = prepared.annotation_overlays.clone();
        self.world_graph_annotations = prepared.world_graph_annotations.clone();
        self.portable_world_annotations = prepared.portable_world_annotations.clone();
    }

    pub(super) fn refresh_annotation_overlays(&mut self) {
        const STYLE: OverlayStyle = OverlayStyle {
            point_radius: 0.5,
            line_radius: 0.25,
        };
        self.annotation_overlays = Arc::new(
            self.scene
                .annotations()
                .iter()
                .map(|annotation| annotation_overlay(annotation, STYLE))
                .collect(),
        );
        self.world_graph_annotations = self.build_world_graph_annotations();
        self.portable_world_annotations = self.build_portable_world_annotations();
    }

    /// Marker/mask compatibility path keeps their established before-annotation ordering.
    pub fn with_deferred_portable_annotations(&self) -> Self {
        let mut result = self.clone();
        result.defer_portable_annotation_fusion = true;
        result
    }
    pub fn portable_annotation_fusion_enabled(&self) -> bool {
        !self.defer_portable_annotation_fusion
    }

    pub fn with_prepared_scene_overlay(
        &self,
        packet: palace_core::gpu::scene_overlay::SceneOverlayPacket,
    ) -> Self {
        let mut result = self.clone();
        result.prepared_scene_overlay = Some(Arc::new(packet));
        result
    }
    pub fn prepared_scene_overlay(
        &self,
    ) -> Option<&palace_core::gpu::scene_overlay::SceneOverlayPacket> {
        self.prepared_scene_overlay.as_deref()
    }

    pub fn portable_world_annotations(
        &self,
    ) -> Option<&palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        self.portable_world_annotations.as_ref()
    }

    pub(super) fn build_portable_world_annotations(
        &self,
    ) -> Option<palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        use palace_core::gpu::world_annotation::{
            WorldAnnotationPacket, LANDMARK_GLYPH, SHOW_THROUGH_VOLUME,
        };
        static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
        let calibration = self.portable_level_transform(0).ok()?;
        let spacing = self.portable_level_spacings().ok()?.into_iter().next()?;
        let physical = |position| {
            let [x, y, z] = calibration.world_to_voxel(position);
            [
                z as f32 * spacing[2],
                y as f32 * spacing[1],
                x as f32 * spacing[0],
            ]
        };
        let mut words = Vec::new();
        for (annotation, overlay) in self
            .annotations()
            .iter()
            .zip(self.annotation_overlays.iter())
        {
            let id = u32::try_from(annotation.id.0.checked_add(1)?).ok()?;
            let show = self.graph_volume_mode(annotation.id) == Some(true)
                || annotation.label.starts_with("\0rozt-object:");
            for primitive in &overlay.primitives {
                let (kind, color, radius, a, b, c) = match *primitive {
                    OverlayPrimitive::Point {
                        center,
                        radius,
                        color_srgb,
                    } => (1, color_srgb, radius, center, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        radius,
                        color_srgb,
                    } => (2, color_srgb, radius, start, end, end),
                    OverlayPrimitive::Triangle {
                        vertices: [a, b, c],
                        color_srgb,
                    } => (3, color_srgb, 0., a, b, c),
                };
                let flags = kind
                    | if show { SHOW_THROUGH_VOLUME } else { 0 }
                    | if kind == 1 && self.is_landmark_annotation(annotation.id) {
                        LANDMARK_GLYPH
                    } else {
                        0
                    };
                let color = u32::from_be_bytes([
                    ((1. - annotation.opacity) * 255.).round() as u8,
                    color[0],
                    color[1],
                    color[2],
                ]);
                words.extend([flags, id, color, radius.to_bits()]);
                words.extend([a, b, c].into_iter().flat_map(physical).map(f32::to_bits));
            }
        }
        if words.is_empty() {
            return None;
        }
        WorldAnnotationPacket::new(NEXT_REVISION.fetch_add(1, Ordering::Relaxed), words.into()).ok()
    }

    pub(super) fn build_world_graph_annotations(
        &self,
    ) -> Option<palace_frame::NativeWorldAnnotationPacket> {
        static NEXT_CACHE_ID: AtomicU64 = AtomicU64::new(1);
        let spacing = self.portable_level_spacings().ok()?.into_iter().next()?;
        let spacing_zyx = [spacing[2], spacing[1], spacing[0]];
        let physical_zyx = |position: [f64; 3]| {
            let [x, y, z] = self.physical_point_voxel_xyz_f64(position).ok()?;
            Some([
                z as f32 * spacing_zyx[0],
                y as f32 * spacing_zyx[1],
                x as f32 * spacing_zyx[2],
            ])
        };
        let mut words = Vec::new();
        let mut count = 0_u32;
        for (annotation, overlay) in self
            .annotations()
            .iter()
            .zip(self.annotation_overlays.iter())
        {
            let Some(show_through) = self.graph_volume_mode(annotation.id) else {
                continue;
            };
            let renderer_id = annotation
                .id
                .0
                .checked_add(1)
                .and_then(|id| u32::try_from(id).ok())?;
            let transparency = ((1.0 - annotation.opacity) * 255.0).round() as u8;
            for primitive in &overlay.primitives {
                let (kind, color, radius, a, b) = match *primitive {
                    OverlayPrimitive::Point {
                        center, color_srgb, ..
                    } => (1_u32, color_srgb, 1.5_f32, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        color_srgb,
                        ..
                    } => (2_u32, color_srgb, 1.0_f32, start, end),
                    // Typed trace graphs expand only to points and segments. Other physical
                    // annotations remain on the projected fallback path.
                    OverlayPrimitive::Triangle { .. } => continue,
                };
                let a = physical_zyx(a)?;
                let b = physical_zyx(b)?;
                let flags = kind | if show_through { 1_u32 << 31 } else { 0 };
                let color = u32::from_be_bytes([transparency, color[0], color[1], color[2]]);
                words.extend([
                    flags,
                    renderer_id,
                    color,
                    radius.to_bits(),
                    a[0].to_bits(),
                    a[1].to_bits(),
                    a[2].to_bits(),
                    b[0].to_bits(),
                    b[1].to_bits(),
                    b[2].to_bits(),
                    b[0].to_bits(),
                    b[1].to_bits(),
                    b[2].to_bits(),
                ]);
                count = count.checked_add(1)?;
            }
        }
        (count > 0).then(|| palace_frame::NativeWorldAnnotationPacket {
            cache_id: NEXT_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            primitive_count: count,
            words: words.into(),
        })
    }

    /// Attach server-owned physical meshes in a reserved, JS-exact ID namespace.
    /// QuPath synchronization preserves these objects independently of its display copy.
    pub fn set_registered_surfaces(
        &mut self,
        annotations: Vec<Annotation>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 < (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        next_annotations.reserve(annotations.len());
        for item in annotations {
            if item.id.0 < (1_u64 << 31)
                || item.id.0 >= ((1_u64 << 32) - 1)
                || !matches!(item.geometry, AnnotationGeometry::TriangleMesh { .. })
            {
                return Err(SessionError::Annotation(
                    "invalid registered surface ID/geometry".into(),
                ));
            }
            item.geometry
                .validate()
                .map_err(|e| SessionError::Annotation(e.to_string()))?;
            next_annotations.push(item);
        }
        self.scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Project QuPath's level-zero XY annotations into this session's physical scene. The
    /// browser editor keeps QuPath GeoJSON as the authority; the scene is the 3D display copy.
    pub fn set_qupath_annotations(
        &mut self,
        items: &[QuPathAnnotation],
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        self.landmark_annotation_ids = Arc::new(HashSet::new());
        self.graph_volume_modes = Arc::new(HashMap::new());
        self.source_annotation_ids = Arc::new(HashMap::new());
        self.instance_annotation_owners = Arc::new(HashMap::new());
        let mut next_id = 0_u64;
        for item in items {
            if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
                let geometries = newvolim_scene::trace_graph::physical_geometry(graph, |p| {
                    self.voxel_point_physical_f64(p).map_err(|e| e.to_string())
                })
                .map_err(SessionError::Annotation)?;
                for geometry in geometries {
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "trace display ID namespace exhausted".into(),
                        ));
                    }
                    let id = AnnotationId(next_id);
                    let converted = Annotation::new(
                        id,
                        item.display_name(),
                        geometry,
                        item.effective_color().unwrap_or([51, 230, 255]),
                    )
                    .map_err(|e| SessionError::Annotation(e.to_string()))?;
                    next_annotations.push(converted);
                    Arc::make_mut(&mut self.source_annotation_ids).insert(id, item.id);
                    Arc::make_mut(&mut self.graph_volume_modes)
                        .insert(id, graph.show_through_volume);
                    next_id += 1;
                }
                continue;
            }
            if let Some(newvolim_protocol::AnnotationSemantic::Landmark(landmark)) = &item.semantic
            {
                if !landmark.enabled {
                    continue;
                }
                let xyz = match landmark.position {
                    newvolim_protocol::LandmarkPosition::D2 { coordinates } => {
                        [coordinates[0], coordinates[1], 0.0]
                    }
                    newvolim_protocol::LandmarkPosition::D3 { coordinates } => coordinates,
                };
                let physical = match landmark.coordinate_system.space {
                    newvolim_protocol::LandmarkCoordinateSpace::LevelZeroVoxelCenter => {
                        self.voxel_point_physical_f64(xyz)?
                    }
                    newvolim_protocol::LandmarkCoordinateSpace::Physical => xyz,
                };
                let converted = Annotation::new(
                    AnnotationId(next_id),
                    item.display_name(),
                    AnnotationGeometry::Point(physical),
                    item.effective_color().unwrap_or([51, 230, 255]),
                )
                .map_err(|error| SessionError::Annotation(error.to_string()))?;
                next_annotations.push(converted);
                Arc::make_mut(&mut self.source_annotation_ids)
                    .insert(AnnotationId(next_id), item.id);
                Arc::make_mut(&mut self.landmark_annotation_ids).insert(AnnotationId(next_id));
                next_id = next_id
                    .checked_add(1)
                    .ok_or_else(|| SessionError::Annotation("annotation IDs exhausted".into()))?;
                continue;
            }
            let frame = item.orthogonal_plane.frame();
            let cut_axis = frame.cut.index();
            let shape_cut = self
                .voxel_shape_xyz
                .map(|shape| shape[cut_axis])
                .unwrap_or(0);
            if item.plane.z < 0 || item.plane.z as u64 >= shape_cut {
                continue;
            }
            let cut = item.plane.z as f64 + 0.5;
            let end_plane = (item.plane.z as u64 + item.z_extent as u64).min(shape_cut - 1);
            let end_cut = end_plane as f64 + 0.5;
            for geometry in std::iter::once(&item.geometry).chain(item.nucleus.iter()) {
                let mut display = self.qupath_scene_geometry(geometry, frame, cut)?;
                if end_cut > cut {
                    display.extend(self.qupath_scene_geometry(geometry, frame, end_cut)?);
                    display.extend(self.qupath_span_connectors(geometry, frame, cut, end_cut)?);
                }
                for geometry in display {
                    Arc::make_mut(&mut self.source_annotation_ids)
                        .insert(AnnotationId(next_id), item.id);
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "QuPath display ID namespace exhausted".into(),
                        ));
                    }
                    let converted = Annotation::new(
                        AnnotationId(next_id),
                        item.display_name(),
                        geometry,
                        item.effective_color().unwrap_or([51, 230, 255]),
                    )
                    .map_err(|error| SessionError::Annotation(error.to_string()))?;
                    next_annotations.push(converted);
                    next_id = next_id.checked_add(1).ok_or_else(|| {
                        SessionError::Annotation("annotation IDs exhausted".into())
                    })?;
                }
            }
        }
        self.scene
            .replace_annotations(next_annotations)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.refresh_annotation_overlays();
        self.next_annotation_id = next_id;
        Ok(())
    }

    pub fn source_annotation_id(&self, id: AnnotationId) -> Option<u64> {
        self.source_annotation_ids.get(&id).copied()
    }

    pub fn instance_annotation_owners(
        &self,
    ) -> &HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner> {
        &self.instance_annotation_owners
    }

    /// Replace only ephemeral source-annotation display records. Registered physical
    /// surfaces have a separate namespace and remain intact. Source stores are never edited.
    pub fn set_instance_annotation_display(
        &mut self,
        items: Vec<(
            Annotation,
            bool,
            Option<bool>,
            newvolim_protocol::ImageAnnotationOwner,
        )>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        next_annotations.reserve(items.len());
        let mut landmarks = HashSet::new();
        let mut graph_modes = HashMap::new();
        let mut sources = HashMap::new();
        let mut owners = HashMap::new();
        for (index, (mut annotation, is_landmark, show_through_volume, owner)) in
            items.into_iter().enumerate()
        {
            if index as u64 >= (1u64 << 31) {
                return Err(SessionError::Annotation(
                    "instance annotation namespace exhausted".into(),
                ));
            }
            let id = AnnotationId(index as u64);
            annotation.id = id;
            annotation
                .geometry
                .validate()
                .map_err(|e| SessionError::Annotation(e.to_string()))?;
            sources.insert(id, owner.annotation_id);
            owners.insert(id, owner);
            if is_landmark {
                landmarks.insert(id);
            }
            if let Some(mode) = show_through_volume {
                graph_modes.insert(id, mode);
            }
            next_annotations.push(annotation);
        }
        self.scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.landmark_annotation_ids = Arc::new(landmarks);
        self.graph_volume_modes = Arc::new(graph_modes);
        self.source_annotation_ids = Arc::new(sources);
        self.instance_annotation_owners = Arc::new(owners);
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Whether a renderer annotation was created from a typed landmark observation.
    pub fn has_embedded_graph_annotations(&self) -> bool {
        self.graph_volume_modes.values().any(|mode| !mode)
    }

    pub fn graph_volume_mode(&self, id: AnnotationId) -> Option<bool> {
        self.graph_volume_modes.get(&id).copied()
    }

    pub fn is_landmark_annotation(&self, id: AnnotationId) -> bool {
        self.landmark_annotation_ids.contains(&id)
    }

    /// A Z-spanning QuPath shape becomes two planar end caps and vertical edges in the 3D
    /// overlay. A long freehand path uses sampled vertical edges to keep the projected packet
    /// bounded independently of the number of Z slices it covers.
    pub(super) fn qupath_span_connectors(
        &self,
        geometry: &QuPathGeometry,
        frame: newvolim_protocol::PlaneFrame,
        cut0: f64,
        cut1: f64,
    ) -> Result<Vec<AnnotationGeometry>, SessionError> {
        let mut points = geometry.markers();
        for path in geometry.outlines() {
            let vertices = if path.len() > 1 && path.first() == path.last() {
                &path[..path.len() - 1]
            } else {
                &path[..]
            };
            if vertices.is_empty() {
                continue;
            }
            let stride = vertices.len().div_ceil(64);
            points.extend(vertices.iter().step_by(stride).copied());
        }
        points
            .into_iter()
            .map(|point| {
                Ok(AnnotationGeometry::Polyline(vec![
                    self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut0))?,
                    self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut1))?,
                ]))
            })
            .collect()
    }

    pub(super) fn qupath_scene_geometry(
        &self,
        geometry: &QuPathGeometry,
        frame: newvolim_protocol::PlaneFrame,
        cut: f64,
    ) -> Result<Vec<AnnotationGeometry>, SessionError> {
        let physical =
            |point: [f64; 2]| self.voxel_point_physical_f64(frame.plane_to_xyz(point, cut));
        let line = |points: &[[f64; 2]]| {
            points
                .iter()
                .copied()
                .map(physical)
                .collect::<Result<Vec<_>, _>>()
        };
        let mut out = Vec::new();
        match geometry {
            QuPathGeometry::Point(point) => out.push(AnnotationGeometry::Point(physical(*point)?)),
            QuPathGeometry::MultiPoint(points) => {
                for point in points {
                    out.push(AnnotationGeometry::Point(physical(*point)?));
                }
            }
            QuPathGeometry::LineString(points) => {
                if points.len() >= 2 {
                    out.push(AnnotationGeometry::Polyline(line(points)?));
                }
            }
            QuPathGeometry::MultiLineString(lines) => {
                for points in lines {
                    if points.len() >= 2 {
                        out.push(AnnotationGeometry::Polyline(line(points)?));
                    }
                }
            }
            QuPathGeometry::Polygon(rings) => {
                for (index, ring) in rings.iter().enumerate() {
                    if ring.len() >= 3 {
                        let points = line(ring)?;
                        out.push(if index == 0 {
                            AnnotationGeometry::Polygon(points)
                        } else {
                            AnnotationGeometry::Polyline(points)
                        });
                    }
                }
            }
            QuPathGeometry::MultiPolygon(polygons) => {
                for rings in polygons {
                    out.extend(self.qupath_scene_geometry(
                        &QuPathGeometry::Polygon(rings.clone()),
                        frame,
                        cut,
                    )?);
                }
            }
        }
        Ok(out)
    }

    /// Map a continuous level-zero XYZ voxel coordinate through the declared NGFF transform.
    pub fn voxel_point_physical_f64(&self, voxel_xyz: [f64; 3]) -> Result<[f64; 3], SessionError> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| SessionError::Annotation("open an OME-Zarr dataset first".into()))?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let (x, y, z) = (
            axis("x")
                .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?,
            axis("y")
                .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?,
            axis("z"),
        );
        let mut point = vec![0.0; multiscale.axes.len()];
        point[x] = voxel_xyz[0];
        point[y] = voxel_xyz[1];
        if let Some(z) = z {
            point[z] = voxel_xyz[2];
        }
        let transformed = level_transform(multiscale, 0)
            .and_then(|transform| transform.apply(&point))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_z = match z {
            Some(z) => transformed[z],
            None => {
                voxel_xyz[2]
                    * portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        Ok([transformed[x], transformed[y], physical_z])
    }

    /// Translate the session-owned scene state into the bounded request consumed by a local
    /// renderer.  The host owns this policy boundary so the webview cannot quietly select a
    /// different layer order or channel page from the persisted scene.
    pub fn layer_render_plan(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<LayerRenderPlan, SessionError> {
        let mut scene = self.scene.clone();
        for (id, dataset) in &self.layer_datasets {
            if !dataset.time_visible {
                if let Some(layer) = scene.layer_mut(*id) {
                    layer.visible = false;
                }
            }
        }
        Ok(LayerRenderPlan::from_scene(&scene, limits)?)
    }

    /// Bind an existing image layer to level zero of the currently opened local OME-Zarr root.
    /// Callers that add another source must bind it explicitly; a layer ID alone never implies a
    /// filesystem path or channel-axis convention.
    pub fn bind_layer_to_open_dataset(&mut self, layer_id: LayerId) -> Result<(), SessionError> {
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before binding a layer".into())
        })?;
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let source = LocalOmeZarrSource::level_zero(root, metadata)?;
        self.layer_sources.insert(layer_id, source);
        Ok(())
    }

    /// Produce renderer-ready image requests coupled to their authorized local OME-Zarr array.
    /// A selected C index is checked against the source's C axis here, after scene policy has
    /// selected visible/enabled content but before any renderer allocates or reads a chunk.
    pub fn local_layer_render_requests(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        let plan = self.layer_render_plan(limits)?;
        plan.image_layers
            .into_iter()
            .map(|layer| {
                let source = self.layer_sources.get(&layer.layer_id).cloned().ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "image layer {} has no bound local OME-Zarr source",
                        layer.layer_id.0
                    ))
                })?;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but its source has {channel_count} channel(s)",
                            layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest { layer, source })
            })
            .collect()
    }

    /// The same bound layer requests, but reading a chosen pyramid level.
    ///
    /// Level *selection* is a per-frame decision; re-admitting the layer is not.
    /// `prepare_portable_image_layer_at_level` takes `&mut self` and requires an empty scene, so
    /// driving a level switch through it would destroy the user's scene every frame. Nothing about
    /// a level is session state though: the source array and its physical transform are both pure
    /// functions of the dataset metadata and the level index, so a renderer can ask for a level
    /// without the session changing at all.
    ///
    /// The layer's own channel selection, transform authority and visibility are untouched; only
    /// the array being read moves.
    pub fn local_layer_render_requests_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        self.local_layer_render_requests(limits)?
            .into_iter()
            .map(|request| {
                let (root, metadata) = self.layer_dataset(request.layer.layer_id)?;
                let mut source = LocalOmeZarrSource::for_level(root, metadata, level)?;
                source.timepoint = request.source.timepoint;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &request.layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but level {level} has {channel_count} channel(s)",
                            request.layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest {
                    layer: request.layer,
                    source,
                })
            })
            .collect()
    }

    /// Resolve one immutable source channel without consulting its current display visibility or
    /// enabled state. Chunk transport is source-data access: toggling a channel in WebGL must not
    /// mutate the server scene merely to make that source readable.
    pub fn local_layer_source_request_at_level(
        &self,
        layer_id: LayerId,
        level: u32,
        source_index: u32,
    ) -> Result<LocalLayerRenderRequest, SessionError> {
        let layer = self.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let state = layer
            .channels
            .get(source_index as usize)
            .cloned()
            .ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "image layer {} has no source channel {source_index}",
                    layer_id.0
                ))
            })?;
        let (root, metadata) = self.layer_dataset(layer_id)?;
        let mut source = LocalOmeZarrSource::for_level(root, metadata, level)?;
        source.timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |bound| bound.timepoint);
        let channel_count = source
            .channel_axis
            .map(|axis| source.shape[axis as usize])
            .unwrap_or(1);
        if u64::from(source_index) >= channel_count {
            return Err(SessionError::LayerSource(format!(
                "image layer {} selected C={source_index} but level {level} has {channel_count} channel(s)",
                layer_id.0
            )));
        }
        Ok(LocalLayerRenderRequest {
            layer: ImageLayerRenderRequest {
                layer_id,
                transform: layer.transform,
                channels: vec![SelectedChannel {
                    source_index,
                    state,
                }],
            },
            source,
        })
    }

    /// Render requests with one level per image layer, in plan order. A scene of layers at
    /// different spacings selects a different pyramid level per layer.
    pub fn local_layer_render_requests_at_levels(
        &self,
        limits: LayerRenderLimits,
        levels: &[u32],
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        if requests.len() != levels.len() {
            return Err(SessionError::LayerSource(format!(
                "{} levels were given for {} image layers",
                levels.len(),
                requests.len()
            )));
        }
        requests
            .into_iter()
            .zip(levels)
            .map(|(request, &level)| {
                let (root, metadata) = self.layer_dataset(request.layer.layer_id)?;
                let mut source = LocalOmeZarrSource::for_level(root, metadata, level)?;
                source.timepoint = request.source.timepoint;
                let channel_count = source
                    .channel_axis
                    .map(|axis| source.shape[axis as usize])
                    .unwrap_or(1);
                for channel in &request.layer.channels {
                    if u64::from(channel.source_index) >= channel_count {
                        return Err(SessionError::LayerSource(format!(
                            "image layer {} selected C={} but level {level} has {channel_count} channel(s)",
                            request.layer.layer_id.0, channel.source_index
                        )));
                    }
                }
                Ok(LocalLayerRenderRequest {
                    layer: request.layer,
                    source,
                })
            })
            .collect()
    }

    /// One layer's chunk plan at its own level for the chunks its residency demanded.
    pub fn layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<LocalLayerChunkPlan, SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|request| {
                if request.layer.layer_id == layer_id {
                    level
                } else {
                    0
                }
            })
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let mut plans =
            self.chunk_plan_for_chunks(vec![request], chunks_xyz, max_chunk_addresses)?;
        plans.pop().ok_or_else(|| {
            SessionError::LayerSource("layer chunk planning produced no plan".into())
        })
    }

    /// Plan an explicit chunk set against a chosen pyramid level.
    pub fn local_layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        self.chunk_plan_for_chunks(
            self.local_layer_render_requests_at_level(limits, level)?,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    /// The physical transform of one pyramid level, for a renderer choosing a level per frame.
    pub fn portable_level_transform(&self, level: u32) -> Result<LayerTransform, SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        portable_axis_aligned_transform(multiscale, level as usize)
    }

    /// One image layer's transform at a pyramid level, from the dataset that layer reads.
    pub fn portable_layer_level_transform(
        &self,
        layer_id: LayerId,
        level: u32,
    ) -> Result<LayerTransform, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let mut transform = portable_axis_aligned_transform(multiscale, level as usize)?;
        if let Some(layer) = self.scene.layer(layer_id) {
            if let Some(source) = self.layer_datasets.get(&layer_id) {
                for d in 0..3 {
                    transform.scale[d] *= source.scene_unit_scale[d];
                    transform.translation[d] *= source.scene_unit_scale[d];
                }
                // Legacy translation edits changed the level-zero effective origin.
                // Carry that physical delta to every level without scaling it by LOD.
                for d in 0..3 {
                    transform.translation[d] +=
                        layer.transform.translation[d] - source.source_transform.translation[d];
                }
            }
            transform.placement = layer.transform.placement;
        }
        Ok(transform)
    }

    /// One image layer's voxel spacings per pyramid level, from the dataset that layer reads.
    pub fn portable_layer_level_spacings(
        &self,
        layer_id: LayerId,
    ) -> Result<Vec<[f32; 3]>, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        (0..multiscale.datasets.len())
            .map(|level| {
                let transform = self.portable_layer_level_transform(layer_id, level as u32)?;
                Ok(transform.scale.map(|value| value.abs() as f32))
            })
            .collect()
    }

    /// Shared physical unit of an image layer's X and Y axes, when both declare the same unit.
    pub fn portable_layer_xy_unit(
        &self,
        layer_id: LayerId,
    ) -> Result<Option<String>, SessionError> {
        self.portable_layer_plane_unit(layer_id, 0, 1)
    }

    /// Shared physical unit of two spatial axes, when both declare the same unit.
    pub fn portable_layer_plane_unit(
        &self,
        layer_id: LayerId,
        horizontal_axis: usize,
        vertical_axis: usize,
    ) -> Result<Option<String>, SessionError> {
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        let unit = |name: &str| {
            multiscale
                .axes
                .iter()
                .find(|axis| axis.name.eq_ignore_ascii_case(name))
                .and_then(|axis| axis.unit.as_deref())
        };
        let names = ["x", "y", "z"];
        let Some(horizontal) = names.get(horizontal_axis) else {
            return Ok(None);
        };
        let Some(vertical) = names.get(vertical_axis) else {
            return Ok(None);
        };
        Ok(match (unit(horizontal), unit(vertical)) {
            (Some(x), Some(y)) if x.eq_ignore_ascii_case(y) => Some(x.to_owned()),
            _ => None,
        })
    }

    /// Native portable-renderer admission: descriptors and local source bindings are derived
    /// from the same ordered scene plan, so page allocation cannot diverge from chunk selection.
    pub fn native_layer_admission(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<(Vec<NativeLayerDescriptor>, Vec<LocalLayerRenderRequest>), SessionError> {
        let plan = self.layer_render_plan(limits)?;
        let descriptors = native_layer_descriptors(&plan)?;
        let requests = self.local_layer_render_requests(limits)?;
        if descriptors.len() != requests.len()
            || descriptors
                .iter()
                .zip(&requests)
                .any(|(descriptor, request)| descriptor.layer_id != request.layer.layer_id)
        {
            return Err(SessionError::LayerSource(
                "native layer descriptor order does not match local source bindings".into(),
            ));
        }
        Ok((descriptors, requests))
    }

    /// Turns ordered local chunk reads into the exact four-page input used by the portable wgpu
    /// recorder.  A descriptor page is assigned to its corresponding enabled channel, preserving
    /// scene order and the descriptor's physical transform for the later draw step.
    pub fn native_portable_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableVolumeInput, SessionError> {
        if descriptors.len() != plans.len() {
            return Err(SessionError::LayerSource(
                "native descriptors do not match local chunk plans".into(),
            ));
        }
        if let ([descriptor], [plan]) = (descriptors.as_slice(), plans) {
            if descriptor.layer_id != plan.request.layer.layer_id {
                return Err(SessionError::LayerSource(
                    "native descriptor does not match its local layer request".into(),
                ));
            }
            if loaded.len() != plan.chunks.len()
                || loaded
                    .iter()
                    .zip(&plan.chunks)
                    .any(|(loaded, planned)| loaded.address != *planned)
            {
                return Err(SessionError::LayerSource(
                    "loaded chunks are not in the approved local chunk-plan order".into(),
                ));
            }
            let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
            let mut dimensions_xyz = None;
            let mut uploads = Vec::new();
            let mut channels = Vec::new();
            let mut next_page = 0_u32;
            for channel in &plan.request.layer.channels {
                let tiles = loaded
                    .iter()
                    .filter(|loaded| loaded.address.channel == channel.source_index)
                    .map(|loaded| {
                        Ok((
                            loaded.address.clone(),
                            portable_words_xyz(
                                &loaded.bytes,
                                &loaded.address,
                                &plan.request.source,
                            )?,
                        ))
                    })
                    .collect::<Result<Vec<_>, SessionError>>()?;
                let (words, dimensions, _) =
                    assemble_portable_xyz_tiles(&tiles, &plan.request.source)?;
                if dimensions_xyz
                    .replace(dimensions)
                    .is_some_and(|previous| previous != dimensions)
                {
                    return Err(SessionError::LayerSource(
                        "selected portable channels do not share one XYZ extent".into(),
                    ));
                }
                let page_count = u32::try_from(words.chunks(page_words).len()).map_err(|_| {
                    SessionError::LayerSource("portable channel page count overflows u32".into())
                })?;
                let end = next_page.checked_add(page_count).ok_or_else(|| {
                    SessionError::LayerSource("portable channel pages overflow u32".into())
                })?;
                if page_count == 0 || end > PortablePageSubmission::PAGE_COUNT {
                    return Err(SessionError::LayerSource(
                        "selected portable channels exceed four static pages".into(),
                    ));
                }
                uploads.extend(words.chunks(page_words).enumerate().map(|(offset, words)| {
                    PortablePageUpload {
                        page: next_page + offset as u32,
                        words: words.to_vec(),
                    }
                }));
                channels.push(PortableVolumeChannel {
                    page_offset: next_page,
                    page_count,
                    transfer: PortableChannelTransfer::from(channel),
                });
                next_page = end;
            }
            let frame = NativePortableFrameInput::new(
                vec![NativeLayerDescriptor {
                    page_offset: 0,
                    page_count: next_page,
                    ..descriptor.clone()
                }],
                PortablePageSubmission::from_uploads(uploads)?,
            )?;
            return NativePortableVolumeInput::new_channels(
                frame,
                dimensions_xyz.ok_or_else(|| {
                    SessionError::LayerSource(
                        "direct portable volume has no channel dimensions".into(),
                    )
                })?,
                portable_scalar_type(&plan.request.source.dtype)?,
                channels,
            )
            .map_err(SessionError::from);
        }
        let mut dimensions_xyz = None;
        let mut scalar_type = None;
        let mut transfer = None;
        let mut loaded_offset = 0_usize;
        let mut uploads = Vec::new();
        for (descriptor, plan) in descriptors.iter().zip(plans) {
            if descriptor.layer_id != plan.request.layer.layer_id
                || descriptor.page_count as usize != plan.request.layer.channels.len()
            {
                return Err(SessionError::LayerSource(
                    "native descriptor does not match its local layer request".into(),
                ));
            }
            for (channel_offset, channel) in plan.request.layer.channels.iter().enumerate() {
                let chunk = plan
                    .chunks
                    .iter()
                    .find(|chunk| chunk.channel == channel.source_index)
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "layer {} has no chunk for selected channel {}",
                            descriptor.layer_id.0, channel.source_index
                        ))
                    })?;
                if plan
                    .chunks
                    .iter()
                    .filter(|candidate| candidate.channel == channel.source_index)
                    .count()
                    != 1
                {
                    return Err(SessionError::LayerSource(format!(
                        "layer {} channel {} needs multiple chunks; portable page admission accepts one spatial chunk per channel",
                        descriptor.layer_id.0, channel.source_index
                    )));
                }
                let loaded_chunk = loaded.get(loaded_offset).ok_or_else(|| {
                    SessionError::LayerSource(
                        "loaded chunk list is shorter than its local chunk plan".into(),
                    )
                })?;
                loaded_offset += 1;
                if loaded_chunk.address != *chunk {
                    return Err(SessionError::LayerSource(
                        "loaded chunks are not in the approved local chunk-plan order".into(),
                    ));
                }
                let words = portable_words_xyz(
                    &loaded_chunk.bytes,
                    &loaded_chunk.address,
                    &plan.request.source,
                )?;
                let chunk_dimensions = portable_dimensions_xyz(
                    &loaded_chunk.address,
                    &plan.request.source,
                    descriptor.layer_id,
                )?;
                let chunk_scalar = portable_scalar_type(&plan.request.source.dtype)?;
                let chunk_transfer = PortableChannelTransfer::from(channel);
                if dimensions_xyz.replace(chunk_dimensions).is_some()
                    || scalar_type.replace(chunk_scalar).is_some()
                    || transfer.replace(chunk_transfer).is_some()
                {
                    return Err(SessionError::LayerSource(
                        "direct portable admission currently accepts one selected image layer; ordered multi-layer composition needs its own scene packet".into(),
                    ));
                }
                uploads.push(PortablePageUpload {
                    page: descriptor.page_offset + channel_offset as u32,
                    words,
                });
            }
        }
        if loaded_offset != loaded.len() {
            return Err(SessionError::LayerSource(
                "loaded chunk list contains entries outside its approved local chunk plan".into(),
            ));
        }
        let submission = PortablePageSubmission::from_uploads(uploads)?;
        let frame = NativePortableFrameInput::new(descriptors, submission)?;
        NativePortableVolumeInput::new(
            frame,
            dimensions_xyz.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no chunk dimensions".into())
            })?,
            scalar_type.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no scalar type".into())
            })?,
            transfer.ok_or_else(|| {
                SessionError::LayerSource("direct portable volume has no channel transfer".into())
            })?,
        )
        .map_err(SessionError::from)
    }

    /// Admit every selected local image layer into one ordered scene packet for the world-ray
    /// recorder. Unlike the direct-volume specialization, each layer retains its own XYZ extent,
    /// voxel origin, transform, and channel ranges while all payloads share four static pages.
    pub fn native_portable_scene_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableSceneInput, SessionError> {
        if descriptors.len() != plans.len() {
            return Err(SessionError::LayerSource(
                "native descriptors do not match local chunk plans".into(),
            ));
        }
        let page_words = (PortablePageSubmission::PAGE_BYTES / 4) as usize;
        let mut loaded_offset = 0_usize;
        let mut next_page = 0_u32;
        let mut uploads = Vec::new();
        let mut scene_descriptors = Vec::new();
        let mut layers = Vec::new();
        for (descriptor, plan) in descriptors.iter().zip(plans) {
            let plan_loaded = loaded
                .get(loaded_offset..loaded_offset + plan.chunks.len())
                .ok_or_else(|| {
                    SessionError::LayerSource(
                        "loaded chunk list is shorter than its approved local chunk plan".into(),
                    )
                })?;
            loaded_offset += plan.chunks.len();
            if descriptor.layer_id != plan.request.layer.layer_id
                || plan_loaded
                    .iter()
                    .zip(&plan.chunks)
                    .any(|(loaded, planned)| loaded.address != *planned)
            {
                return Err(SessionError::LayerSource(
                    "loaded chunks are not in approved local layer-plan order".into(),
                ));
            }
            let first_chunk = plan.chunks.first().ok_or_else(|| {
                SessionError::LayerSource("portable scene layer has no chunks".into())
            })?;
            let voxel_origin_xyz = std::array::from_fn(|axis| {
                first_chunk.spatial_chunk_xyz[axis]
                    .checked_mul(plan.request.source.spatial_chunk_shape(axis))
                    .ok_or_else(|| {
                        SessionError::LayerSource(
                            "portable scene voxel origin overflows u64".into(),
                        )
                    })
            });
            let [origin_x, origin_y, origin_z] = voxel_origin_xyz;
            let voxel_origin_xyz = [origin_x?, origin_y?, origin_z?];
            let mut dimensions_xyz = None;
            let mut channels = Vec::new();
            for channel in &plan.request.layer.channels {
                let tiles = plan_loaded
                    .iter()
                    .filter(|loaded| loaded.address.channel == channel.source_index)
                    .map(|loaded| {
                        Ok((
                            loaded.address.clone(),
                            portable_words_xyz(
                                &loaded.bytes,
                                &loaded.address,
                                &plan.request.source,
                            )?,
                        ))
                    })
                    .collect::<Result<Vec<_>, SessionError>>()?;
                let (words, dimensions, _) =
                    assemble_portable_xyz_tiles(&tiles, &plan.request.source)?;
                if dimensions_xyz
                    .replace(dimensions)
                    .is_some_and(|previous| previous != dimensions)
                {
                    return Err(SessionError::LayerSource(
                        "portable scene channels do not share one XYZ extent".into(),
                    ));
                }
                let page_count = u32::try_from(words.chunks(page_words).len()).map_err(|_| {
                    SessionError::LayerSource(
                        "portable scene channel page count overflows u32".into(),
                    )
                })?;
                let end = next_page.checked_add(page_count).ok_or_else(|| {
                    SessionError::LayerSource("portable scene pages overflow u32".into())
                })?;
                if page_count == 0 || end > PortablePageSubmission::PAGE_COUNT {
                    return Err(SessionError::LayerSource(
                        "selected portable scene exceeds four static pages".into(),
                    ));
                }
                uploads.extend(words.chunks(page_words).enumerate().map(|(offset, words)| {
                    PortablePageUpload {
                        page: next_page + offset as u32,
                        words: words.to_vec(),
                    }
                }));
                channels.push(PortableVolumeChannel {
                    page_offset: next_page,
                    page_count,
                    transfer: PortableChannelTransfer::from(channel),
                });
                next_page = end;
            }
            let dimensions_xyz = dimensions_xyz.ok_or_else(|| {
                SessionError::LayerSource("portable scene layer has no channel dimensions".into())
            })?;
            scene_descriptors.push(NativeLayerDescriptor {
                layer_id: descriptor.layer_id,
                page_offset: channels
                    .first()
                    .map(|channel| channel.page_offset)
                    .unwrap_or(next_page),
                page_count: channels.iter().map(|channel| channel.page_count).sum(),
                transform: descriptor.transform,
            });
            layers.push(PortableSceneLayerInput {
                layer_id: descriptor.layer_id,
                transform: descriptor.transform,
                voxel_origin_xyz,
                dimensions_xyz,
                scalar_type: portable_scalar_type(&plan.request.source.dtype)?,
                channels,
            });
        }
        if loaded_offset != loaded.len() {
            return Err(SessionError::LayerSource(
                "loaded chunks contain entries outside approved local chunk plans".into(),
            ));
        }
        NativePortableSceneInput::new(
            NativePortableFrameInput::new(
                scene_descriptors,
                PortablePageSubmission::from_uploads(uploads)?,
            )?,
            layers,
        )
        .map_err(SessionError::from)
    }

    /// Expand bound layer requests into a bounded set of concrete Zarr chunk assets.  `region`
    /// is expressed in XYZ chunk coordinates, while every resulting `coordinates` vector keeps
    /// the dataset's original axis order for direct use by a v2/v3 store adapter.
    pub fn local_layer_chunk_plan(
        &self,
        limits: LayerRenderLimits,
        region: SpatialChunkRegion,
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if region.extent_xyz.contains(&0) {
            return Err(SessionError::LayerSource(
                "spatial chunk region extent must be non-zero".into(),
            ));
        }
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        let requests = self.local_layer_render_requests(limits)?;
        let mut remaining = max_chunk_addresses;
        requests
            .into_iter()
            .map(|request| {
                let source = &request.source;
                let spatial_counts: [u64; 3] = std::array::from_fn(|xyz| {
                    source.spatial_shape(xyz).div_ceil(source.spatial_chunk_shape(xyz))
                });
                let end_xyz = [
                    region.origin_xyz[0]
                        .checked_add(u64::from(region.extent_xyz[0]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                    region.origin_xyz[1]
                        .checked_add(u64::from(region.extent_xyz[1]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                    region.origin_xyz[2]
                        .checked_add(u64::from(region.extent_xyz[2]))
                        .ok_or_else(|| {
                            SessionError::LayerSource("spatial chunk region overflows u64".into())
                        })?,
                ];
                if region
                    .origin_xyz
                    .iter()
                    .zip(end_xyz.iter().zip(spatial_counts.iter()))
                    .any(|(origin, (end, count))| *origin >= *count || *end > *count)
                {
                    return Err(SessionError::LayerSource(format!(
                        "spatial chunk region {:?}+{:?} is outside source chunk grid {:?}",
                        region.origin_xyz, region.extent_xyz, spatial_counts
                    )));
                }
                let count = usize::try_from(region.extent_xyz[0])
                    .ok()
                    .and_then(|count| count.checked_mul(region.extent_xyz[1] as usize))
                    .and_then(|count| count.checked_mul(region.extent_xyz[2] as usize))
                    .and_then(|count| count.checked_mul(request.layer.channels.len()))
                    .ok_or_else(|| SessionError::LayerSource("chunk address count overflows usize".into()))?;
                if count > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk request needs {count} addresses but only {remaining} remain in its bound"
                    )));
                }
                remaining -= count;
                let mut chunks = Vec::with_capacity(count);
                for channel in &request.layer.channels {
                    for z in region.origin_xyz[2]..end_xyz[2] {
                        for y in region.origin_xyz[1]..end_xyz[1] {
                            for x in region.origin_xyz[0]..end_xyz[0] {
                                chunks.push(chunk_address(&request, channel, [x, y, z])?);
                            }
                        }
                    }
                }
                Ok(LocalLayerChunkPlan { request, chunks })
            })
            .collect()
    }

    /// Expand bound layer requests over an **explicit** set of XYZ chunk coordinates.
    ///
    /// The region planner can only describe a box, which is why the desktop scene route had to be
    /// told which chunks to render by its caller. Demand-driven planning produces whatever set the
    /// renderer actually missed, which is generally not a box. Both planners build their addresses
    /// through the same `chunk_address` helper, so path construction, axis order, channel and
    /// timepoint placement, and edge-aware logical extents cannot drift apart.
    pub fn local_layer_chunk_plan_for_chunks(
        &self,
        limits: LayerRenderLimits,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        if chunks_xyz.is_empty() {
            return Err(SessionError::LayerSource(
                "explicit chunk plan needs at least one chunk".into(),
            ));
        }
        self.chunk_plan_for_chunks(
            self.local_layer_render_requests(limits)?,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    pub(super) fn chunk_plan_for_chunks(
        &self,
        requests: Vec<LocalLayerRenderRequest>,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        if max_chunk_addresses == 0 {
            return Err(SessionError::LayerSource(
                "chunk-address capacity must be non-zero".into(),
            ));
        }
        if chunks_xyz.is_empty() {
            return Err(SessionError::LayerSource(
                "explicit chunk plan needs at least one chunk".into(),
            ));
        }
        let mut remaining = max_chunk_addresses;
        requests
            .into_iter()
            .map(|request| {
                let source = &request.source;
                let spatial_counts: [u64; 3] = std::array::from_fn(|xyz| {
                    source.spatial_shape(xyz).div_ceil(source.spatial_chunk_shape(xyz))
                });
                let mut unique: Vec<[u64; 3]> = Vec::with_capacity(chunks_xyz.len());
                for chunk in chunks_xyz {
                    if chunk
                        .iter()
                        .zip(spatial_counts.iter())
                        .any(|(coordinate, count)| *coordinate >= *count)
                    {
                        return Err(SessionError::LayerSource(format!(
                            "chunk {chunk:?} is outside source chunk grid {spatial_counts:?}"
                        )));
                    }
                    if !unique.contains(chunk) {
                        unique.push(*chunk);
                    }
                }
                // Ascending order keeps this plan a pure function of the demanded set, matching
                // `PortableChunkPlan`, whose page ordinals are static binding slots.
                unique.sort_unstable();
                let count = unique
                    .len()
                    .checked_mul(request.layer.channels.len())
                    .ok_or_else(|| {
                        SessionError::LayerSource("chunk address count overflows usize".into())
                    })?;
                if count > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk request needs {count} addresses but only {remaining} remain in its bound"
                    )));
                }
                remaining -= count;
                let mut addresses = Vec::with_capacity(count);
                for channel in &request.layer.channels {
                    for chunk in &unique {
                        addresses.push(chunk_address(&request, channel, *chunk)?);
                    }
                }
                Ok(LocalLayerChunkPlan {
                    request,
                    chunks: addresses,
                })
            })
            .collect()
    }

    /// Physical voxel spacing of every declared pyramid level, finest first.
    ///
    /// This is the input `palace_core::gpu::select_portable_level` needs, and it must come from
    /// each dataset's own NGFF coordinate transformations: a pyramid can downsample its axes by
    /// different factors per level, which is exactly the case the committed anisotropic fixture
    /// covers, so reusing level zero's spacing would choose the wrong level.
    pub fn portable_level_spacings(&self) -> Result<Vec<[f32; 3]>, SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before reading levels".into())
        })?;
        let multiscale = metadata.multiscales.first().ok_or_else(|| {
            SessionError::LayerSource("dataset has no multiscale metadata".into())
        })?;
        (0..multiscale.datasets.len())
            .map(|level| {
                let transform = portable_axis_aligned_transform(multiscale, level)?;
                Ok(transform.scale.map(|value| value.abs() as f32))
            })
            .collect()
    }

    /// Assemble one channel's demanded chunks into the page layout `PortableChunkPlan` computed.
    ///
    /// [`Self::native_portable_page_admission`] builds a dense XYZ subvolume spanning a box. This
    /// instead concatenates each demanded chunk in ascending chunk-index order, which is the
    /// layout the residency map and the portable shader address, and which a demand-driven set
    /// generally cannot express as a box.
    ///
    /// Every chunk is checked against the plan's own offsets rather than trusted: a chunk whose
    /// word count or placement disagrees with what was planned is refused, because rendering it
    /// would silently read a neighbour's scalars through the residency map.
    /// The chunk cache's `(hits, misses, chunks, words)`.
    pub fn chunk_cache_stats(&self) -> (u64, u64, usize, usize) {
        let stats = self.pixels.cache.stats();
        (
            stats.hits(),
            stats.misses,
            stats.resident_chunks as usize,
            (stats.resident_bytes / 4) as usize,
        )
    }

    pub fn packed_pages_for_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Result<Option<Vec<palace_core::gpu::PortableTensorPage>>, SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|mut cache| cache.get(&key, plan))
    }

    pub fn most_recent_packed_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<palace_core::gpu::PortableChunkPlan>, SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))
            .map(|cache| cache.most_recent_plan(&key))
    }

    pub fn packed_plan_scalar_ranges(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
        scalar_type: PortableScalarType,
    ) -> Result<Vec<Option<[f32; 2]>>, SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        self.packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?
            .scalar_ranges_for_plan(&key, plan, pages, scalar_type)
    }

    pub fn remember_packed_pages(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
    ) -> Result<(), SessionError> {
        let timepoint = self
            .layer_sources
            .get(&layer_id)
            .map_or(0, |source| source.timepoint);
        let key = (
            self.layer_dataset(layer_id)?.0.to_path_buf(),
            layer_id.0,
            level,
            timepoint,
            channel,
        );
        let mut cache = self
            .packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?;
        let bytes = pages.iter().map(|page| page.words().len() as u64 * 4).sum();
        if let Some(lease) = self.pixels.cache_lease(bytes) {
            cache.insert(key, plan, pages, lease);
        }
        Ok(())
    }

    pub fn page_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.packed_pages
            .lock()
            .map(|cache| cache.stats())
            .unwrap_or((0, 0, 0, 0))
    }

    /// Native-width X-fastest XYZ chunks from the shared decoded source cache.
    pub fn layer_chunk_native_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<(NativeChunkScalar, Vec<Arc<Vec<u8>>>), SessionError> {
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|r| {
                if r.layer.layer_id == layer_id {
                    level
                } else {
                    0
                }
            })
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let source = &request.source;
        let scalar = native_chunk_scalar(&source.dtype)?;
        let counts: [u64; 3] = std::array::from_fn(|axis| {
            source
                .spatial_shape(axis)
                .div_ceil(source.spatial_chunk_shape(axis).max(1))
        });
        let coordinates = chunk_indices
            .iter()
            .map(|&index| {
                let index = u64::from(index);
                [
                    index % counts[0],
                    (index / counts[0]) % counts[1],
                    index / (counts[0] * counts[1]),
                ]
            })
            .collect::<Vec<_>>();
        let plan = self.layer_chunk_plan_for_chunks_at_level(
            limits,
            layer_id,
            level,
            &coordinates,
            4_096,
        )?;
        let root = self.layer_dataset(layer_id)?.0.to_path_buf();
        // A path is not a content identity. Jobs may atomically replace an array in place while
        // retaining its shape, chunks and dtype; the registry's source revision is the explicit
        // invalidation boundary shared with browser caches. Include it here so neither an opened
        // codec pipeline nor decoded chunks can survive such a replacement under the old key.
        let source_revision = self
            .layer_datasets
            .get(&layer_id)
            .map_or("", |dataset| dataset.source_revision.as_str());
        let dtype = blockflow_dtype(&source.dtype)?;
        let identity = format!(
            "{}::{}::{source_revision}::{:?}::{:?}::{}",
            root.display(),
            source.array_path,
            source.shape,
            source.chunk_shape,
            source.dtype
        );
        let reader = self
            .pixels
            .local_reader(&identity, &root, &source.array_path)?;
        let array = self
            .pixels
            .cache
            .register_shared(
                &identity,
                &source
                    .shape
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>(),
                &source
                    .chunk_shape
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>(),
                dtype,
                ArrayPolicy::default(),
                Arc::new(LocalArrayFetcher { reader }),
            )
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        let chunks = coordinates
            .iter()
            .map(|coordinate| {
                let address = plan
                    .chunks
                    .iter()
                    .find(|address| {
                        address.channel == channel && address.spatial_chunk_xyz == *coordinate
                    })
                    .ok_or_else(|| {
                        SessionError::LayerSource(format!(
                            "chunk {coordinate:?} of channel {channel} was not planned"
                        ))
                    })?;
                let start = address
                    .coordinates
                    .iter()
                    .zip(&source.chunk_shape)
                    .map(|(coordinate, chunk)| (coordinate * chunk) as usize)
                    .collect::<Vec<_>>();
                let shape = address
                    .logical_extent
                    .iter()
                    .map(|&value| value as usize)
                    .collect::<Vec<_>>();
                let region = Region::new(&start, &shape);
                let bytes = self
                    .pixels
                    .cache
                    .read_region_bytes(array, &region)
                    .map_err(|error| SessionError::LayerSource(error.to_string()))?;
                portable_native_bytes_xyz(&bytes, address, source, scalar).map(Arc::new)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok((scalar, chunks))
    }

    /// Plan and charge source chunks before any asset IO or decoding. This shares the same address
    /// planner as `layer_chunk_native_cached`, so resource admission cannot underestimate edge
    /// chunks, channel/time chunks, or non-spatial axes through a second coordinate model.
    pub fn layer_chunk_transport_budget(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunks_xyz: &[[u64; 3]],
    ) -> Result<super::ChunkTransportBudget, SessionError> {
        let limits = LayerRenderLimits::new(usize::MAX, usize::MAX);
        let requests = self.local_layer_render_requests(limits)?;
        let levels = requests
            .iter()
            .map(|request| u32::from(request.layer.layer_id == layer_id) * level)
            .collect::<Vec<_>>();
        let request = self
            .local_layer_render_requests_at_levels(limits, &levels)?
            .into_iter()
            .find(|request| request.layer.layer_id == layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("layer {} is not in the render plan", layer_id.0))
            })?;
        let scalar = native_chunk_scalar(&request.source.dtype)?;
        let plan =
            self.layer_chunk_plan_for_chunks_at_level(limits, layer_id, level, chunks_xyz, 4_096)?;
        let mut decoded_bytes = 0_usize;
        // Both binary chunk routes carry a fixed envelope plus a per-chunk length record. Charge
        // a conservative common framing bound in addition to the widest scalar representation.
        let mut response_bytes = 16_usize;
        for coordinate in chunks_xyz {
            let address = plan
                .chunks
                .iter()
                .find(|address| {
                    address.channel == channel && address.spatial_chunk_xyz == *coordinate
                })
                .ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "chunk {coordinate:?} of channel {channel} was not planned"
                    ))
                })?;
            let decoded_scalars = address
                .logical_extent
                .iter()
                .try_fold(1_usize, |count, value| {
                    count.checked_mul(usize::try_from(*value).ok()?)
                })
                .ok_or_else(|| {
                    SessionError::LayerSource("decoded source-chunk size overflow".into())
                })?;
            let spatial_scalars = (0..3)
                .try_fold(1_usize, |count, axis| {
                    count.checked_mul(
                        usize::try_from(
                            request
                                .source
                                .logical_extent_xyz(&address.logical_extent, axis),
                        )
                        .ok()?,
                    )
                })
                .ok_or_else(|| {
                    SessionError::LayerSource("source-chunk response size overflow".into())
                })?;
            decoded_bytes = decoded_bytes
                .checked_add(decoded_scalars.checked_mul(scalar.bytes()).ok_or_else(|| {
                    SessionError::LayerSource("decoded source-chunk byte size overflow".into())
                })?)
                .ok_or_else(|| {
                    SessionError::LayerSource("decoded source request overflow".into())
                })?;
            response_bytes = response_bytes
                .checked_add(
                    spatial_scalars
                        .checked_mul(4)
                        .and_then(|bytes| bytes.checked_add(8))
                        .ok_or_else(|| {
                            SessionError::LayerSource("source response byte size overflow".into())
                        })?,
                )
                .ok_or_else(|| SessionError::LayerSource("source response size overflow".into()))?;
        }
        Ok(super::ChunkTransportBudget {
            decoded_bytes,
            response_bytes,
        })
    }

    /// The words of the named chunks (grid indices, X fastest) of one layer, level and source
    /// channel, in request order. Palace consumes one `u32` per scalar; the raw 2D path calls
    /// [`Self::layer_chunk_native_cached`] directly and never pays this widening cost.
    pub fn layer_chunk_words_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<Vec<Arc<Vec<u32>>>, SessionError> {
        let (scalar, chunks) =
            self.layer_chunk_native_cached(limits, layer_id, level, channel, chunk_indices)?;
        chunks
            .iter()
            .map(|bytes| native_chunk_words(bytes, scalar).map(Arc::new))
            .collect()
    }

    /// One loaded chunk as X-fastest XYZ words: what a page holds for it. For the client
    /// residency route, which ships chunk words instead of pages.
    pub fn chunk_words_xyz(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &LoadedLocalChunk,
    ) -> Result<Vec<u32>, SessionError> {
        portable_words_xyz(&loaded.bytes, &loaded.address, &plan.request.source)
    }

    pub fn portable_chunk_plan_pages(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &[LoadedLocalChunk],
        chunk_plan: &palace_core::gpu::PortableChunkPlan,
        channel: u32,
    ) -> Result<Vec<Vec<u32>>, SessionError> {
        let source = &plan.request.source;
        let dimensions: [u32; 3] = std::array::from_fn(|axis| source.spatial_shape(axis) as u32);
        let chunk_shape: [u32; 3] =
            std::array::from_fn(|axis| source.spatial_chunk_shape(axis) as u32);
        if chunk_plan.grid().dimensions_xyz() != dimensions
            || chunk_plan.grid().chunk_shape_xyz() != chunk_shape
        {
            return Err(SessionError::LayerSource(format!(
                "portable chunk plan grid {:?}/{:?} does not match source grid {dimensions:?}/{chunk_shape:?}",
                chunk_plan.grid().dimensions_xyz(),
                chunk_plan.grid().chunk_shape_xyz()
            )));
        }
        let [x_count, y_count, _] = chunk_plan.grid().counts_xyz();
        let mut pages: Vec<Vec<u32>> = vec![Vec::new(); chunk_plan.page_words().len()];
        for planned in chunk_plan.chunks() {
            let located = loaded
                .iter()
                .find(|entry| {
                    entry.address.channel == channel
                        && linear_chunk_index(entry.address.spatial_chunk_xyz, x_count, y_count)
                            == Some(planned.chunk_index)
                })
                .ok_or_else(|| {
                    SessionError::LayerSource(format!(
                        "planned chunk {} of channel {channel} was not read",
                        planned.chunk_index
                    ))
                })?;
            let words = portable_words_xyz(&located.bytes, &located.address, source)?;
            let expected = planned
                .logical_xyz
                .iter()
                .try_fold(1_usize, |count, extent| count.checked_mul(*extent as usize))
                .ok_or_else(|| {
                    SessionError::LayerSource("planned chunk word count overflows usize".into())
                })?;
            if words.len() != expected {
                return Err(SessionError::LayerSource(format!(
                    "chunk {} holds {} words but the plan sized it at {expected}",
                    planned.chunk_index,
                    words.len()
                )));
            }
            let page = pages.get_mut(planned.page as usize).ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "chunk {} names page {} outside the plan",
                    planned.chunk_index, planned.page
                ))
            })?;
            if page.len() != planned.first_word as usize {
                return Err(SessionError::LayerSource(format!(
                    "chunk {} starts at word {} of page {} but the plan placed it at {}",
                    planned.chunk_index,
                    page.len(),
                    planned.page,
                    planned.first_word
                )));
            }
            page.extend(words);
        }
        for (page, expected) in pages.iter().zip(chunk_plan.page_words()) {
            if page.len() != *expected as usize {
                return Err(SessionError::LayerSource(format!(
                    "assembled page holds {} words but the plan sized it at {expected}",
                    page.len()
                )));
            }
        }
        Ok(pages)
    }

    /// Read only addresses emitted by [`Self::local_layer_chunk_plan`].  The plan remains the
    /// authority for both path traversal protection and the edge-aware byte count expected from
    /// an uncompressed scalar chunk.
    pub fn read_local_layer_chunks(
        &self,
        plans: &[LocalLayerChunkPlan],
        max_asset_bytes: u64,
        max_total_bytes: u64,
    ) -> Result<Vec<LoadedLocalChunk>, SessionError> {
        if max_asset_bytes == 0 || max_total_bytes == 0 {
            return Err(SessionError::LayerSource(
                "chunk byte budgets must be non-zero".into(),
            ));
        }
        let mut remaining = max_total_bytes;
        let mut loaded = Vec::new();
        for plan in plans {
            let (root, _) = self.layer_dataset(plan.request.layer.layer_id)?;
            if plan.request.source.root != root.display().to_string() {
                return Err(SessionError::LayerSource(
                    "chunk plan source does not match its layer's canonical dataset root".into(),
                ));
            }
            let bytes_per_element = portable_dtype_width(&plan.request.source.dtype)? as u64;
            for address in &plan.chunks {
                let expected = address
                    .logical_extent
                    .iter()
                    .try_fold(bytes_per_element, |bytes, extent| {
                        bytes.checked_mul(*extent)
                    })
                    .ok_or_else(|| {
                        SessionError::LayerSource("chunk byte length overflows u64".into())
                    })?;
                if expected > max_asset_bytes || expected > remaining {
                    return Err(SessionError::LayerSource(format!(
                        "chunk {} requires {expected} bytes, exceeding remaining budget {} or per-asset budget {max_asset_bytes}",
                        address.asset_path, remaining
                    )));
                }
                // Decoded through `zarrs`: the array's own codec chain, whatever it is, and
                // exactly the chunk's logical region — so compressed stores read like raw ones.
                let start = address
                    .coordinates
                    .iter()
                    .zip(&plan.request.source.chunk_shape)
                    .map(|(coordinate, extent)| {
                        coordinate.checked_mul(*extent).ok_or_else(|| {
                            SessionError::LayerSource("chunk origin overflows u64".into())
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let bytes = read_array_region(
                    root,
                    &plan.request.source.array_path,
                    &start,
                    &address.logical_extent,
                )
                .map_err(|error| {
                    SessionError::LayerSource(format!("chunk {}: {error}", address.asset_path))
                })?;
                if bytes.len() as u64 != expected {
                    return Err(SessionError::LayerSource(format!(
                        "chunk {} has {} bytes, expected edge-aware {expected}",
                        address.asset_path,
                        bytes.len()
                    )));
                }
                remaining -= expected;
                loaded.push(LoadedLocalChunk {
                    address: address.clone(),
                    bytes,
                });
            }
        }
        Ok(loaded)
    }

    /// Converts a unit Palace camera ray in the opened level-zero array's native axis order to
    /// physical annotation coordinates. Palace currently embeds an NGFF source with the first
    /// *dataset-local* scale operation; this bridge intentionally mirrors that representation,
    /// then applies the complete NGFF transform (including shared transforms and translation)
    /// before reordering to `[x, y, z]`.
    ///
    /// The returned distance factor is essential: the PFM attachment measures Palace-local
    /// world distance, while annotation picking runs in the physical NGFF coordinate system.
    /// A translated or anisotropic transform therefore cannot silently compare incompatible
    /// units.
    pub fn palace_ray_to_physical(
        &self,
        palace_origin: [f64; 3],
        palace_direction: [f64; 3],
    ) -> Result<PalacePhysicalRay, SessionError> {
        if palace_origin
            .iter()
            .chain(palace_direction.iter())
            .any(|value| !value.is_finite())
        {
            return Err(SessionError::Annotation(
                "Palace camera ray contains a non-finite component".into(),
            ));
        }
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before converting a camera ray".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        if multiscale.axes.len() != 3 {
            return Err(SessionError::Annotation(format!(
                "Palace ray conversion requires exactly three array axes, found {}",
                multiscale.axes.len()
            )));
        }
        let dataset = multiscale.datasets.first().ok_or_else(|| {
            SessionError::Annotation("dataset has no level-zero array metadata".into())
        })?;
        fn scale_in(transform: &CoordinateTransformation) -> Option<&[f64]> {
            match transform {
                CoordinateTransformation::Scale { scale } => Some(scale),
                CoordinateTransformation::Sequence { transformations } => {
                    transformations.iter().find_map(scale_in)
                }
                _ => None,
            }
        }
        let spacing = dataset
            .coordinate_transformations
            .iter()
            .find_map(scale_in)
            .unwrap_or(&[1.0, 1.0, 1.0]);
        if spacing.len() != multiscale.axes.len()
            || spacing
                .iter()
                .any(|value| !value.is_finite() || *value <= 0.0)
        {
            return Err(SessionError::Annotation(
                "Palace level-zero scale must be finite, positive, and match the array axes".into(),
            ));
        }
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| SessionError::Annotation(format!("multiscale lacks a {name} axis")))
        };
        let x = axis_index("x")?;
        let y = axis_index("y")?;
        let z = axis_index("z")?;
        let voxel_origin = palace_origin
            .iter()
            .zip(spacing)
            .map(|(coordinate, scale)| coordinate / scale)
            .collect::<Vec<_>>();
        let voxel_endpoint = voxel_origin
            .iter()
            .zip(palace_direction.iter().zip(spacing))
            .map(|(origin, (direction, scale))| origin + direction / scale)
            .collect::<Vec<_>>();
        let transform = level_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_origin = transform
            .apply(&voxel_origin)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_endpoint = transform
            .apply(&voxel_endpoint)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let origin = [physical_origin[x], physical_origin[y], physical_origin[z]];
        let direction = [
            physical_endpoint[x] - physical_origin[x],
            physical_endpoint[y] - physical_origin[y],
            physical_endpoint[z] - physical_origin[z],
        ];
        let physical_distance_per_palace_unit = direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if physical_distance_per_palace_unit <= f64::EPSILON {
            return Err(SessionError::Annotation(
                "Palace camera ray collapses under the NGFF transform".into(),
            ));
        }
        Ok(PalacePhysicalRay {
            ray: PickRay::new(origin, direction)
                .map_err(|error| SessionError::Annotation(error.to_string()))?,
            physical_distance_per_palace_unit,
        })
    }

    /// Converts a normalized direct-portable XYZ voxel ray to physical annotation coordinates.
    /// Unlike Palace's source-local ray, this starts in level-zero voxel units already; its
    /// distance factor therefore converts one unit of the portable ray parameter to NGFF space.
    pub fn portable_voxel_ray_to_physical(
        &self,
        origin_xyz: [f64; 3],
        direction_xyz: [f64; 3],
    ) -> Result<PalacePhysicalRay, SessionError> {
        if origin_xyz
            .iter()
            .chain(direction_xyz.iter())
            .any(|value| !value.is_finite())
        {
            return Err(SessionError::Annotation(
                "portable camera ray contains a non-finite component".into(),
            ));
        }
        let length = direction_xyz
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if !(0.999..=1.001).contains(&length) {
            return Err(SessionError::Annotation(
                "portable camera ray direction is not normalized".into(),
            ));
        }
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before converting a camera ray".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|candidate| candidate.name.eq_ignore_ascii_case(name))
        };
        let xyz = [
            Some(
                axis("x")
                    .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?,
            ),
            Some(
                axis("y")
                    .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?,
            ),
            axis("z"),
        ];
        let mut voxel_origin = vec![0.0; multiscale.axes.len()];
        let mut voxel_endpoint = vec![0.0; multiscale.axes.len()];
        for component in 0..3 {
            if let Some(axis) = xyz[component] {
                voxel_origin[axis] = origin_xyz[component];
                voxel_endpoint[axis] = origin_xyz[component] + direction_xyz[component];
            }
        }
        let transform = level_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_origin = transform
            .apply(&voxel_origin)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_endpoint = transform
            .apply(&voxel_endpoint)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let virtual_z_scale = portable_axis_aligned_transform(multiscale, 0)
            .map_err(|error| SessionError::Annotation(error.to_string()))?
            .scale[2];
        let origin = std::array::from_fn(|component| match xyz[component] {
            Some(axis) => physical_origin[axis],
            None => origin_xyz[component] * virtual_z_scale,
        });
        let direction = std::array::from_fn(|component| match xyz[component] {
            Some(axis) => physical_endpoint[axis] - physical_origin[axis],
            None => direction_xyz[component] * virtual_z_scale,
        });
        let physical_distance_per_palace_unit = direction
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        if physical_distance_per_palace_unit <= f64::EPSILON {
            return Err(SessionError::Annotation(
                "portable camera ray collapses under the NGFF transform".into(),
            ));
        }
        Ok(PalacePhysicalRay {
            ray: PickRay::new(origin, direction)
                .map_err(|error| SessionError::Annotation(error.to_string()))?,
            physical_distance_per_palace_unit,
        })
    }

    /// Converts one physical `[x, y, z]` coordinate into a nearest level-zero voxel for a
    /// display overlay. The physical coordinate remains the persisted authority.
    pub fn physical_point_voxel_xyz(&self, physical: [f64; 3]) -> Result<[u64; 3], SessionError> {
        Ok(self
            .physical_point_voxel_xyz_f64(physical)?
            .map(|value| value.round() as u64))
    }

    /// Converts one physical point into an unrounded level-zero voxel position. This is the
    /// camera-projection form: rounding first would visibly move an annotation before Palace's
    /// perspective transform is applied.
    pub fn physical_point_voxel_xyz_f64(
        &self,
        physical: [f64; 3],
    ) -> Result<[f64; 3], SessionError> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            SessionError::Annotation(
                "open an OME-Zarr dataset before projecting annotations".into(),
            )
        })?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let x = axis_index("x")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?;
        let y = axis_index("y")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?;
        let z = axis_index("z");
        let mut world = vec![0.0; multiscale.axes.len()];
        world[x] = physical[0];
        world[y] = physical[1];
        if let Some(z) = z {
            world[z] = physical[2];
        }
        let voxel = level_transform(multiscale, 0)
            .and_then(|transform| transform.inverse_apply(&world))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let voxel_z = match z {
            Some(z) => voxel[z],
            None => {
                physical[2]
                    / portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        let xyz = [voxel[x], voxel[y], voxel_z];
        if xyz.iter().any(|value| !value.is_finite() || *value < 0.0) {
            return Err(SessionError::Annotation(
                "physical point maps outside voxel space".into(),
            ));
        }
        if let Some(shape) = self.voxel_shape_xyz {
            if xyz
                .iter()
                .zip(shape)
                .any(|(value, extent)| *value > extent as f64)
            {
                return Err(SessionError::Annotation(
                    "physical point maps outside array bounds".into(),
                ));
            }
        }
        Ok(xyz)
    }

    /// Projects the visible perimeter of a persisted annotation to display-only level-zero voxel
    /// points. Rectangles and ellipses deliberately become their outlines here: physical scene
    /// geometry remains authoritative while the 2D canvas receives enough points to draw the
    /// same shape without inventing a voxel-aligned ROI.
    /// A caller must keep the physical geometry as the source of truth and avoid drawing a
    /// marker if any vertex cannot be inverted safely.
    pub fn annotation_voxel_points(
        &self,
        annotation: &Annotation,
    ) -> Result<Vec<[u64; 3]>, SessionError> {
        let points: Vec<[f64; 3]> = match &annotation.geometry {
            AnnotationGeometry::Point(point) => vec![*point],
            AnnotationGeometry::Polyline(points) | AnnotationGeometry::Polygon(points) => {
                points.clone()
            }
            // A mesh has topology, not a single perimeter: avoid joining vertices into a false 2D polygon.
            AnnotationGeometry::TriangleMesh { .. } => return Ok(Vec::new()),
            AnnotationGeometry::Rectangle { center, half_axes } => {
                let [first, second] = *half_axes;
                vec![
                    std::array::from_fn(|axis| center[axis] - first[axis] - second[axis]),
                    std::array::from_fn(|axis| center[axis] + first[axis] - second[axis]),
                    std::array::from_fn(|axis| center[axis] + first[axis] + second[axis]),
                    std::array::from_fn(|axis| center[axis] - first[axis] + second[axis]),
                ]
            }
            AnnotationGeometry::Ellipse { center, radii } => (0..32)
                .map(|index| {
                    let angle = std::f64::consts::TAU * index as f64 / 32.0;
                    std::array::from_fn(|axis| {
                        center[axis] + radii[0][axis] * angle.cos() + radii[1][axis] * angle.sin()
                    })
                })
                .collect(),
        };
        points
            .iter()
            .copied()
            .map(|physical| self.physical_point_voxel_xyz(physical))
            .collect()
    }

    /// Removes an annotation by its stable session-local identifier. Coordinates remain owned by
    /// the scene until this explicit operation; reopening a dataset is the other deliberate
    /// reset boundary.
    pub fn remove_annotation(&mut self, id: AnnotationId) -> Result<Annotation, SessionError> {
        let removed = self.scene.remove_annotation(id).ok_or_else(|| {
            SessionError::Annotation(format!("annotation {} does not exist", id.0))
        })?;
        self.refresh_annotation_overlays();
        Ok(removed)
    }

    /// Export only stable physical annotation state. This is an explicit desktop action; the
    /// app never writes annotations merely by opening a dataset.
    pub fn export_annotations(&self, path: impl AsRef<Path>) -> Result<(), SessionError> {
        let dataset_root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::AnnotationDocument(
                "open an OME-Zarr dataset before exporting annotations".into(),
            )
        })?;
        let document = AnnotationDocument {
            format_version: if self
                .annotations()
                .iter()
                .any(|a| matches!(a.geometry, AnnotationGeometry::TriangleMesh { .. }))
            {
                ANNOTATION_DOCUMENT_VERSION
            } else {
                1
            },
            dataset_root: dataset_root.display().to_string(),
            coordinate_units: self.annotation_coordinate_units(),
            annotations: self.annotations().to_vec(),
        };
        let encoded = serde_json::to_vec_pretty(&document)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        fs::write(path, encoded)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))
    }

    /// Validate the entire document before changing session state. Importing annotations for a
    /// different canonical root is rejected rather than relying on coincidental voxel geometry.
    pub fn import_annotations(&mut self, path: impl AsRef<Path>) -> Result<(), SessionError> {
        self.import_annotation_document(path.as_ref(), false)
    }

    /// Merge a dataset-bound document atomically, assigning fresh IDs while retaining existing annotations.
    pub fn merge_annotations(&mut self, path: impl AsRef<Path>) -> Result<(), SessionError> {
        self.import_annotation_document(path.as_ref(), true)
    }

    pub(super) fn annotation_coordinate_units(&self) -> Option<String> {
        let (_, units) = self.spatial_calibration().ok()?;
        let first = units[0].clone()?;
        units
            .iter()
            .all(|u| u.as_deref() == Some(first.as_str()))
            .then_some(first)
    }

    pub(super) fn import_annotation_document(
        &mut self,
        path: &Path,
        merge: bool,
    ) -> Result<(), SessionError> {
        let bytes =
            fs::read(path).map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        let document: AnnotationDocument = serde_json::from_slice(&bytes)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        if !(1..=ANNOTATION_DOCUMENT_VERSION).contains(&document.format_version) {
            return Err(SessionError::AnnotationDocument(format!(
                "unsupported annotation document version {}",
                document.format_version
            )));
        }
        let dataset_root = self.dataset_root.as_ref().ok_or_else(|| {
            SessionError::AnnotationDocument(
                "open an OME-Zarr dataset before importing annotations".into(),
            )
        })?;
        if document.dataset_root != dataset_root.display().to_string() {
            return Err(SessionError::AnnotationDocument(
                "annotation document belongs to a different dataset root".into(),
            ));
        }
        let has_mesh = document
            .annotations
            .iter()
            .any(|a| matches!(a.geometry, AnnotationGeometry::TriangleMesh { .. }));
        if has_mesh
            && (document.format_version < 2
                || document.coordinate_units.is_none()
                || document.coordinate_units != self.annotation_coordinate_units())
        {
            return Err(SessionError::AnnotationDocument(
                "mesh document requires version 2 and matching explicit physical coordinate units"
                    .into(),
            ));
        }
        let mut scene = if merge {
            self.scene.clone()
        } else {
            Scene::default()
        };
        let mut next_annotation_id = if merge {
            self.next_annotation_id
        } else {
            0_u64
        };
        for mut annotation in document.annotations {
            if merge {
                annotation.id = AnnotationId(next_annotation_id);
            }
            annotation
                .geometry
                .validate()
                .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
            next_annotation_id =
                next_annotation_id.max(annotation.id.0.checked_add(1).ok_or_else(|| {
                    SessionError::AnnotationDocument(
                        "annotation identifier space is exhausted".into(),
                    )
                })?);
            scene
                .insert_annotation(annotation)
                .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        }
        self.scene = scene;
        self.refresh_annotation_overlays();
        self.next_annotation_id = next_annotation_id;
        Ok(())
    }

    /// Test-only: a point at an exact physical position, bypassing voxel rounding. Pick tests
    /// place annotations on a pixel's own ray at a chosen distance from the first-opacity
    /// surface, which only means something if the point is *exactly* there.
    #[cfg(test)]
    pub fn add_point_annotation_physical(
        &mut self,
        label: impl Into<String>,
        physical: [f64; 3],
    ) -> Result<Annotation, SessionError> {
        let geometry = AnnotationGeometry::Point(physical);
        geometry
            .validate()
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.insert_annotation(label, geometry)
    }

    /// Add a point from the linked slice crosshair. `voxel_xyz` is converted through the first
    /// displayed NGFF level before being retained, so annotations never encode an accidental
    /// cubic-voxel assumption.
    pub fn add_point_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_xyz: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        self.validate_voxel_point(voxel_xyz)?;
        let physical = self.physical_point(voxel_xyz)?;
        self.insert_annotation(label, AnnotationGeometry::Point(physical))
    }

    /// Add a polygon from level-zero voxel vertices. The persisted geometry is converted through
    /// the declared NGFF transform point-by-point, so a planar 2D ROI remains physically correct
    /// on anisotropic data rather than storing display-pixel or cubic-voxel coordinates.
    pub fn add_polygon_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_points: impl IntoIterator<Item = [u64; 3]>,
    ) -> Result<Annotation, SessionError> {
        // Stop consuming as soon as the bounded document format is exceeded.  This method is
        // also used below the Tauri command boundary, so callers passing a streaming iterator
        // cannot force an unbounded intermediate allocation before validation.
        let voxel_points = voxel_points
            .into_iter()
            .take(MAX_ANNOTATION_VERTICES + 1)
            .collect::<Vec<_>>();
        if voxel_points.len() > MAX_ANNOTATION_VERTICES {
            return Err(SessionError::Annotation(format!(
                "annotation has more than {MAX_ANNOTATION_VERTICES} vertices"
            )));
        }
        let physical = voxel_points
            .into_iter()
            .map(|point| {
                self.validate_voxel_point(point)?;
                self.physical_point(point)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.insert_annotation(label, AnnotationGeometry::Polygon(physical))
    }

    /// Add an axis-aligned-on-the-selected-slice rectangle from opposite level-zero voxel
    /// corners. The resulting centre and half axes remain fully physical, so anisotropic and
    /// affine NGFF datasets do not acquire display-pixel geometry.
    pub fn add_rectangle_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let (center, half_axes) = self.planar_roi_basis(first, opposite)?;
        self.insert_annotation(label, AnnotationGeometry::Rectangle { center, half_axes })
    }

    /// Add an ellipse inscribed in the rectangle defined by two opposite voxel corners.
    pub fn add_ellipse_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let (center, radii) = self.planar_roi_basis(first, opposite)?;
        self.insert_annotation(label, AnnotationGeometry::Ellipse { center, radii })
    }

    pub(super) fn planar_roi_basis(
        &self,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<([f64; 3], [[f64; 3]; 2]), SessionError> {
        self.validate_voxel_point(first)?;
        self.validate_voxel_point(opposite)?;
        let fixed_axes = (0..3).filter(|&axis| first[axis] == opposite[axis]).count();
        if fixed_axes != 1 {
            return Err(SessionError::Annotation(
                "rectangle and ellipse corners must share exactly one slice axis".into(),
            ));
        }
        let varying = (0..3)
            .filter(|&axis| first[axis] != opposite[axis])
            .collect::<Vec<_>>();
        let mut first_axis = first;
        first_axis[varying[0]] = opposite[varying[0]];
        let mut second_axis = first;
        second_axis[varying[1]] = opposite[varying[1]];
        let first_physical = self.physical_point(first)?;
        let opposite_physical = self.physical_point(opposite)?;
        let first_axis_physical = self.physical_point(first_axis)?;
        let second_axis_physical = self.physical_point(second_axis)?;
        Ok((
            std::array::from_fn(|axis| (first_physical[axis] + opposite_physical[axis]) * 0.5),
            [
                std::array::from_fn(|axis| {
                    (first_axis_physical[axis] - first_physical[axis]) * 0.5
                }),
                std::array::from_fn(|axis| {
                    (second_axis_physical[axis] - first_physical[axis]) * 0.5
                }),
            ],
        ))
    }

    pub(super) fn insert_annotation(
        &mut self,
        label: impl Into<String>,
        geometry: AnnotationGeometry,
    ) -> Result<Annotation, SessionError> {
        let id = AnnotationId(self.next_annotation_id);
        let next_annotation_id = self.next_annotation_id.checked_add(1).ok_or_else(|| {
            SessionError::Annotation("annotation identifier space is exhausted".into())
        })?;
        let annotation = Annotation::new(id, label, geometry, [255, 216, 72])
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.scene
            .insert_annotation(annotation.clone())
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.refresh_annotation_overlays();
        self.next_annotation_id = next_annotation_id;
        Ok(annotation)
    }

    pub(super) fn validate_voxel_point(&self, voxel_xyz: [u64; 3]) -> Result<(), SessionError> {
        if let Some(shape) = self.voxel_shape_xyz {
            if voxel_xyz
                .iter()
                .zip(shape)
                .any(|(value, extent)| *value >= extent)
            {
                return Err(SessionError::Annotation(
                    "annotation voxel point lies outside array bounds".into(),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn physical_point(&self, voxel_xyz: [u64; 3]) -> Result<[f64; 3], SessionError> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| SessionError::Annotation("open an OME-Zarr dataset first".into()))?;
        let multiscale = metadata
            .multiscales
            .first()
            .ok_or_else(|| SessionError::Annotation("dataset has no multiscale metadata".into()))?;
        if multiscale.datasets.is_empty() {
            return Err(SessionError::Annotation(
                "dataset has no level-zero array metadata".into(),
            ));
        }
        let axis_index = |name: &str| {
            multiscale
                .axes
                .iter()
                .position(|axis| axis.name.eq_ignore_ascii_case(name))
        };
        let x = axis_index("x")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks an x axis".into()))?;
        let y = axis_index("y")
            .ok_or_else(|| SessionError::Annotation("multiscale lacks a y axis".into()))?;
        let z = axis_index("z");
        let mut point = vec![0.0; multiscale.axes.len()];
        point[x] = voxel_xyz[0] as f64;
        point[y] = voxel_xyz[1] as f64;
        if let Some(z) = z {
            point[z] = voxel_xyz[2] as f64;
        }
        let transformed = level_transform(multiscale, 0)
            .and_then(|transform| transform.apply(&point))
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        let physical_z = match z {
            Some(z) => transformed[z],
            None => {
                voxel_xyz[2] as f64
                    * portable_axis_aligned_transform(multiscale, 0)
                        .map_err(|error| SessionError::Annotation(error.to_string()))?
                        .scale[2]
            }
        };
        Ok([transformed[x], transformed[y], physical_z])
    }
}
