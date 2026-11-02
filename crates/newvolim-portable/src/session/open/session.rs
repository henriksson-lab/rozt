use super::super::{
    default_publication, image_layer_for_dataset, layer_timeline, local_source_identity,
    portable_axis_aligned_transform, read_array_info, read_dataset_metadata,
    scene_time_in_layer_units, scene_unit_conversion, select_timeline_index, Arc,
    CachePublicationProof, DatasetMetadata, DepthScale, LayerDataset, LayerId, LocalOmeZarrSource,
    LocalSession, MetadataError, Mutex, Path, PathBuf, PinnedDatasetVersion, Scene, SessionError,
    SessionPageCache, SessionSummary, TimeSelectionPolicy,
};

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
        let (dataset_id, source_revision) = local_source_identity(&root);
        self.layer_datasets.insert(
            layer_id,
            LayerDataset {
                root,
                metadata,
                instance_id: "primary".into(),
                dataset_id,
                publication: default_publication(),
                source_revision,
                cache_publication: CachePublicationProof::UnpinnedSnapshot,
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
        let dataset_id = dataset_id.into();
        let source_revision = source_revision.into();
        if dataset_id.trim().is_empty() || source_revision.trim().is_empty() {
            return Err(SessionError::LayerSource(
                "image-layer cache identity requires non-empty dataset and source revision".into(),
            ));
        }
        if !self.layer_datasets.contains_key(&layer_id) {
            return Err(SessionError::LayerSource(format!(
                "scene has no image layer {}",
                layer_id.0
            )));
        }
        let mut page_cache = self
            .packed_pages
            .lock()
            .map_err(|_| SessionError::LayerSource("page cache lock was poisoned".into()))?;
        let source = self.layer_datasets.get_mut(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
        })?;
        source.dataset_id = dataset_id;
        source.publication = publication;
        source.source_revision = source_revision;
        source.cache_publication = CachePublicationProof::PinnedPublication;
        page_cache.invalidate_layer(layer_id.0);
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
        let cache_publication = if dataset_id.trim().is_empty() || source_revision.trim().is_empty()
        {
            CachePublicationProof::UnpinnedSnapshot
        } else {
            CachePublicationProof::PinnedPublication
        };
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|error| SessionError::Metadata(MetadataError::Io(error)))?;
        if !root.is_dir() {
            return Err(SessionError::NotDirectory(root));
        }
        let metadata = read_dataset_metadata(&root)?;
        let (fallback_dataset_id, fallback_source_revision) = local_source_identity(&root);
        let dataset_id = if dataset_id.is_empty() {
            fallback_dataset_id
        } else {
            dataset_id
        };
        let source_revision = if source_revision.is_empty() {
            fallback_source_revision
        } else {
            source_revision
        };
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
                cache_publication,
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
    pub(in crate::session) fn layer_dataset(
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

    pub(in crate::session) fn summary_with_shape(
        &self,
        voxel_shape_xyz: Option<[u64; 3]>,
    ) -> SessionSummary {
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
}
