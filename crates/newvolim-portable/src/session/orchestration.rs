use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use crate::render_budget::{assess_storage, LevelGeometry, StorageBudget};
use newvolim_io::{
    level_transform, read_array_info, read_dataset_metadata, select_timeline_index,
    DatasetMetadata, MetadataError, TimeSelectionPolicy,
};
use newvolim_protocol::{
    BSplineEdit,
    ChannelSummary, ImageInstanceDisplayState, LayerChannelSummary, PinnedDatasetVersion,
};
use newvolim_render::{
    annotation_primitive_batch, AnnotationPrimitiveBatch, AnnotationPrimitiveBatchBuilder,
    LayerRenderLimits, LayerRenderPlan, NativeLayerDescriptor, NativePortableSceneInput,
    NativePortableVolumeInput, OverlayPrimitive, OverlayStyle, PortableScalarType,
};
use newvolim_scene::authoring::{
    Annotation as AuthoredAnnotation, AnnotationContent, Geometry as AuthoredGeometry,
};
use newvolim_scene::{
    Annotation, AnnotationGeometry, AnnotationId, ChannelState, ChannelWindow, LayerId,
    LayerTransform,
};

use super::cache::{PackedPageKey, SessionPageCache};
use super::chunks::{
    portable_dtype_width, ChunkSessionView, ChunkTransportBudget, DatasetPixels, LoadedLocalChunk,
    LocalLayerChunkPlan, LocalLayerRenderRequest, NativeChunkScalar, SpatialChunkRegion,
};
use super::model::{
    default_publication, load_deformation_sidecar, next_deformation_revision,
    CachePublicationProof, ChunkRuntime, DepthScale, LayerDataset,
    LocalSession, PalaceNativeScalarChannel, SessionError, SessionSummary,
};
use super::open::{
    image_layer_for_dataset, layer_timeline, local_source_identity,
    portable_axis_aligned_transform, scene_time_in_layer_units, scene_unit_conversion,
    LocalOmeZarrSource, VIRTUAL_SPATIAL_AXIS,
};
#[cfg(feature = "gpu-runtime")]
use super::renderer_context::PortableRendererContext;
#[cfg(not(feature = "gpu-runtime"))]
use super::renderer_context_disabled::PortableRendererContext;

impl LocalSession {
    fn chunk_view(&self) -> ChunkSessionView<'_> {
        ChunkSessionView {
            dataset: &self.dataset_source,
            layers: &self.layer_scene,
            annotations: &self.annotation_scene,
            runtime: &self.chunk_runtime,
        }
    }

    pub fn layer_render_plan(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<LayerRenderPlan, SessionError> {
        self.chunk_view().layer_render_plan(limits)
    }

    pub fn bind_layer_to_open_dataset(&mut self, layer_id: LayerId) -> Result<(), SessionError> {
        let layer = self.annotation_scene.scene.layer(layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("scene has no layer {}", layer_id.0))
        })?;
        if layer.kind != newvolim_scene::LayerKind::Image {
            return Err(SessionError::LayerSource(format!(
                "layer {} is not an image layer",
                layer_id.0
            )));
        }
        let root = self.dataset_source.root().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before binding a layer".into())
        })?;
        let metadata = self.dataset_source.metadata().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let source = LocalOmeZarrSource::level_zero(root, metadata)?;
        self.layer_scene.sources.insert(layer_id, source);
        Ok(())
    }

    pub fn local_layer_render_requests(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        self.chunk_view().local_layer_render_requests(limits)
    }

    pub fn local_layer_render_requests_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        self.chunk_view()
            .local_layer_render_requests_at_level(limits, level)
    }

    pub fn local_layer_source_request_at_level(
        &self,
        layer_id: LayerId,
        level: u32,
        source_index: u32,
    ) -> Result<LocalLayerRenderRequest, SessionError> {
        self.chunk_view()
            .local_layer_source_request_at_level(layer_id, level, source_index)
    }

    pub fn local_layer_render_requests_at_levels(
        &self,
        limits: LayerRenderLimits,
        levels: &[u32],
    ) -> Result<Vec<LocalLayerRenderRequest>, SessionError> {
        self.chunk_view()
            .local_layer_render_requests_at_levels(limits, levels)
    }

    pub fn layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<LocalLayerChunkPlan, SessionError> {
        self.chunk_view().layer_chunk_plan_for_chunks_at_level(
            limits,
            layer_id,
            level,
            chunks_xyz,
            max_chunk_addresses,
        )
    }

    pub fn local_layer_chunk_plan_for_chunks_at_level(
        &self,
        limits: LayerRenderLimits,
        level: u32,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        self.chunk_view()
            .local_layer_chunk_plan_for_chunks_at_level(
                limits,
                level,
                chunks_xyz,
                max_chunk_addresses,
            )
    }

    pub fn portable_level_transform(&self, level: u32) -> Result<LayerTransform, SessionError> {
        self.chunk_view().portable_level_transform(level)
    }

    pub fn portable_layer_level_transform(
        &self,
        layer_id: LayerId,
        level: u32,
    ) -> Result<LayerTransform, SessionError> {
        self.chunk_view()
            .portable_layer_level_transform(layer_id, level)
    }

    pub fn portable_layer_level_spacings(
        &self,
        layer_id: LayerId,
    ) -> Result<Vec<[f32; 3]>, SessionError> {
        self.chunk_view().portable_layer_level_spacings(layer_id)
    }

    pub fn portable_layer_xy_unit(
        &self,
        layer_id: LayerId,
    ) -> Result<Option<String>, SessionError> {
        self.chunk_view().portable_layer_xy_unit(layer_id)
    }

    pub fn portable_layer_plane_unit(
        &self,
        layer_id: LayerId,
        horizontal_axis: usize,
        vertical_axis: usize,
    ) -> Result<Option<String>, SessionError> {
        self.chunk_view()
            .portable_layer_plane_unit(layer_id, horizontal_axis, vertical_axis)
    }

    pub fn native_layer_admission(
        &self,
        limits: LayerRenderLimits,
    ) -> Result<(Vec<NativeLayerDescriptor>, Vec<LocalLayerRenderRequest>), SessionError> {
        self.chunk_view().native_layer_admission(limits)
    }

    pub fn native_portable_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableVolumeInput, SessionError> {
        self.chunk_view()
            .native_portable_page_admission(descriptors, plans, loaded)
    }

    pub fn native_portable_scene_page_admission(
        &self,
        descriptors: Vec<NativeLayerDescriptor>,
        plans: &[LocalLayerChunkPlan],
        loaded: &[LoadedLocalChunk],
    ) -> Result<NativePortableSceneInput, SessionError> {
        self.chunk_view()
            .native_portable_scene_page_admission(descriptors, plans, loaded)
    }

    pub fn local_layer_chunk_plan(
        &self,
        limits: LayerRenderLimits,
        region: SpatialChunkRegion,
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        self.chunk_view()
            .local_layer_chunk_plan(limits, region, max_chunk_addresses)
    }

    pub fn local_layer_chunk_plan_for_chunks(
        &self,
        limits: LayerRenderLimits,
        chunks_xyz: &[[u64; 3]],
        max_chunk_addresses: usize,
    ) -> Result<Vec<LocalLayerChunkPlan>, SessionError> {
        self.chunk_view()
            .local_layer_chunk_plan_for_chunks(limits, chunks_xyz, max_chunk_addresses)
    }

    pub fn portable_level_spacings(&self) -> Result<Vec<[f32; 3]>, SessionError> {
        self.chunk_view().portable_level_spacings()
    }

    pub fn layer_chunk_native_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<(NativeChunkScalar, Vec<Arc<Vec<u8>>>), SessionError> {
        self.chunk_view()
            .layer_chunk_native_cached(limits, layer_id, level, channel, chunk_indices)
    }

    pub fn layer_chunk_transport_budget(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunks_xyz: &[[u64; 3]],
    ) -> Result<ChunkTransportBudget, SessionError> {
        self.chunk_view()
            .layer_chunk_transport_budget(layer_id, level, channel, chunks_xyz)
    }

    pub fn layer_chunk_words_cached(
        &self,
        limits: LayerRenderLimits,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        chunk_indices: &[u32],
    ) -> Result<Vec<Arc<Vec<u32>>>, SessionError> {
        self.chunk_view()
            .layer_chunk_words_cached(limits, layer_id, level, channel, chunk_indices)
    }

    pub fn chunk_words_xyz(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &LoadedLocalChunk,
    ) -> Result<Vec<u32>, SessionError> {
        self.chunk_view().chunk_words_xyz(plan, loaded)
    }

    pub fn portable_chunk_plan_pages(
        &self,
        plan: &LocalLayerChunkPlan,
        loaded: &[LoadedLocalChunk],
        chunk_plan: &palace_core::gpu::PortableChunkPlan,
        channel: u32,
    ) -> Result<Vec<Vec<u32>>, SessionError> {
        self.chunk_view()
            .portable_chunk_plan_pages(plan, loaded, chunk_plan, channel)
    }

    pub fn read_local_layer_chunks(
        &self,
        plans: &[LocalLayerChunkPlan],
        max_asset_bytes: u64,
        max_total_bytes: u64,
    ) -> Result<Vec<LoadedLocalChunk>, SessionError> {
        self.chunk_view()
            .read_local_layer_chunks(plans, max_asset_bytes, max_total_bytes)
    }
    pub fn with_dataset_pixels(pixels: DatasetPixels) -> Self {
        Self {
            chunk_runtime: ChunkRuntime::new(pixels, PortableRendererContext::default()),
            ..Self::default()
        }
    }

    pub fn with_dataset_pixels_and_renderer(
        pixels: DatasetPixels,
        portable_renderer: PortableRendererContext,
    ) -> Self {
        Self {
            chunk_runtime: ChunkRuntime::new(pixels, portable_renderer),
            ..Self::default()
        }
    }

    pub fn dataset_pixels(&self) -> DatasetPixels {
        self.chunk_runtime.cloned_pixels()
    }

    pub fn source_identity(
        &self,
        layer_id: LayerId,
        timepoint: u32,
    ) -> Result<newvolim_protocol::SourceIdentity, SessionError> {
        self.layer_scene.source_identity(layer_id, timepoint)
    }

    pub fn chunk_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.chunk_runtime.chunk_cache_stats()
    }

    fn packed_page_key(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<PackedPageKey>, SessionError> {
        self.layer_scene.packed_page_key(layer_id, level, channel)
    }

    pub fn packed_pages_for_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
    ) -> Result<Option<Vec<palace_core::gpu::PortableTensorPage>>, SessionError> {
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            return Ok(None);
        };
        self.chunk_runtime.packed_pages_for_plan(&key, plan)
    }

    pub fn most_recent_packed_plan(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
    ) -> Result<Option<palace_core::gpu::PortableChunkPlan>, SessionError> {
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            return Ok(None);
        };
        self.chunk_runtime.most_recent_packed_plan(&key)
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
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            let fallback_key = PackedPageKey {
                root: PathBuf::new(),
                layer_id: layer_id.0,
                instance_id: String::new(),
                dataset_id: String::new(),
                publication: 0,
                source_revision: String::new(),
                array_path: String::new(),
                dtype: String::new(),
                level,
                timepoint: 0,
                channel,
            };
            return SessionPageCache::default().scalar_ranges_for_plan(
                &fallback_key,
                plan,
                pages,
                scalar_type,
            );
        };
        self.chunk_runtime
            .packed_plan_scalar_ranges(&key, plan, pages, scalar_type)
    }

    pub fn remember_packed_pages(
        &self,
        layer_id: LayerId,
        level: u32,
        channel: u32,
        plan: &palace_core::gpu::PortableChunkPlan,
        pages: &[palace_core::gpu::PortableTensorPage],
    ) -> Result<(), SessionError> {
        let Some(key) = self.packed_page_key(layer_id, level, channel)? else {
            return Ok(());
        };
        self.chunk_runtime.remember_packed_pages(key, plan, pages)
    }

    pub fn page_cache_stats(&self) -> (u64, u64, usize, usize) {
        self.chunk_runtime.page_cache_stats()
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_device(&self) -> Option<&(wgpu::Device, wgpu::Queue)> {
        self.chunk_runtime.renderer().device()
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_recorder(&self) -> Option<&palace_wgpu::WgpuRuntimeRecorder> {
        self.chunk_runtime.renderer().recorder()
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_gpu_total_ms(&self) -> f64 {
        self.portable_recorder()
            .map_or(0.0, palace_wgpu::WgpuRuntimeRecorder::scene_gpu_total_ms)
    }

    #[cfg(feature = "gpu-runtime")]
    pub fn portable_host_phase_totals(&self) -> palace_wgpu::SceneHostPhaseSnapshot {
        self.portable_recorder().map_or_else(
            palace_wgpu::SceneHostPhaseSnapshot::default,
            palace_wgpu::WgpuRuntimeRecorder::scene_host_phase_totals,
        )
    }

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
        if !self.annotation_scene.scene.layers().is_empty() {
            return Err(SessionError::LayerSource(
                "default portable layer can only be prepared for an empty scene".into(),
            ));
        }
        let root = self.dataset_source.cloned_root().ok_or_else(|| {
            SessionError::LayerSource(
                "open a local OME-Zarr dataset before preparing a layer".into(),
            )
        })?;
        let metadata = self.dataset_source.cloned_metadata().ok_or_else(|| {
            SessionError::LayerSource("opened dataset has no parsed metadata".into())
        })?;
        let layer_id = LayerId(0);
        let (layer, source) =
            image_layer_for_dataset(layer_id, "OME-Zarr level 0", &root, &metadata, level)?;
        let (timeline, time_unit) = layer_timeline(&root, &metadata, &source)?;
        self.layer_scene.scene_time = timeline.first().copied().unwrap_or(0.0);
        let source_transform = layer.transform;
        self.annotation_scene
            .scene
            .insert_layer(layer)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        self.layer_scene.sources.insert(layer_id, source.clone());
        let (dataset_id, source_revision) = local_source_identity(&root);
        let deformation = load_deformation_sidecar(&root);
        self.layer_scene.datasets.insert(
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
                deformation,
            },
        );
        self.layer_scene.next_layer_id = 1;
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
        if !self.layer_scene.datasets.contains_key(&layer_id) {
            return Err(SessionError::LayerSource(format!(
                "scene has no image layer {}",
                layer_id.0
            )));
        }
        let source = self
            .layer_scene
            .datasets
            .get_mut(&layer_id)
            .ok_or_else(|| {
                SessionError::LayerSource(format!("scene has no image layer {}", layer_id.0))
            })?;
        source.dataset_id = dataset_id;
        source.publication = publication;
        source.source_revision = source_revision;
        source.cache_publication = CachePublicationProof::PinnedPublication;
        self.chunk_runtime.invalidate_layer(layer_id.0)?;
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
        if self.dataset_source.root().is_none() {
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
        let layer_id = LayerId(self.layer_scene.next_layer_id.max(1));
        let instance_id = if requested_instance_id.trim().is_empty() {
            format!("image-{}", layer_id.0)
        } else {
            requested_instance_id.trim().to_owned()
        };
        if self
            .layer_scene
            .datasets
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
            .layer_scene
            .datasets
            .get(&LayerId(0))
            .and_then(|dataset| dataset.time_unit.as_deref());
        let layer_time = scene_time_in_layer_units(
            self.layer_scene.scene_time,
            reference_time_unit,
            time_unit.as_deref(),
        )?;
        if source.time_axis.is_some() {
            source.timepoint = select_timeline_index(
                &timeline,
                layer_time,
                self.layer_scene.time_selection_policy,
            )
            .and_then(|index| u32::try_from(index).ok())
            .ok_or_else(|| {
                SessionError::LayerSource(format!(
                    "scene time {} has no acquisition under {:?}",
                    self.layer_scene.scene_time, self.layer_scene.time_selection_policy
                ))
            })?;
        }
        let reference = self
            .dataset_source
            .metadata()
            .ok_or_else(|| SessionError::LayerSource("missing reference metadata".into()))?;
        let scene_unit_scale = scene_unit_conversion(reference, &metadata)?;
        layer.transform.scale =
            std::array::from_fn(|d| layer.transform.scale[d] * scene_unit_scale[d]);
        layer.transform.translation =
            std::array::from_fn(|d| layer.transform.translation[d] * scene_unit_scale[d]);
        let source_transform = layer.transform;
        let enabled_channels = self
            .annotation_scene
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
        self.annotation_scene
            .scene
            .insert_layer(layer)
            .map_err(|error| SessionError::LayerSource(error.to_string()))?;
        self.layer_scene.sources.insert(layer_id, source);
        let deformation = load_deformation_sidecar(&root);
        self.layer_scene.datasets.insert(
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
                deformation,
            },
        );
        self.layer_scene.next_layer_id = layer_id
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
        if let Some(dataset) = self.layer_scene.datasets.get(&layer_id) {
            return Ok((&dataset.root, &dataset.metadata));
        }
        let root = self.dataset_source.root().ok_or_else(|| {
            SessionError::LayerSource("open a local OME-Zarr dataset before rendering".into())
        })?;
        let metadata = self.dataset_source.metadata().ok_or_else(|| {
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
        self.chunk_runtime.reset_packed_pages();
        self.layer_scene.reset_for_dataset();
        self.annotation_scene.reset_for_dataset();
        self.dataset_source.install(root, metadata, voxel_shape_xyz);
        Ok(self.summary())
    }

    pub fn summary(&self) -> SessionSummary {
        self.summary_with_shape(self.dataset_source.voxel_shape_xyz())
    }

    pub(in crate::session) fn summary_with_shape(
        &self,
        voxel_shape_xyz: Option<[u64; 3]>,
    ) -> SessionSummary {
        let metadata = self.dataset_source.metadata();
        SessionSummary {
            dataset_root: self
                .dataset_source
                .root()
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
        self.dataset_source.cloned_root()
    }

    pub fn palace_ray_to_physical(
        &self,
        palace_origin: [f64; 3],
        palace_direction: [f64; 3],
    ) -> Result<super::PalacePhysicalRay, SessionError> {
        self.dataset_source
            .palace_ray_to_physical(palace_origin, palace_direction)
    }

    pub fn portable_voxel_ray_to_physical(
        &self,
        origin_xyz: [f64; 3],
        direction_xyz: [f64; 3],
    ) -> Result<super::PalacePhysicalRay, SessionError> {
        self.dataset_source
            .portable_voxel_ray_to_physical(origin_xyz, direction_xyz)
    }

    pub fn physical_point_voxel_xyz(&self, physical: [f64; 3]) -> Result<[u64; 3], SessionError> {
        self.dataset_source.physical_point_voxel_xyz(physical)
    }

    pub fn physical_point_voxel_xyz_f64(
        &self,
        physical: [f64; 3],
    ) -> Result<[f64; 3], SessionError> {
        self.dataset_source.physical_point_voxel_xyz_f64(physical)
    }

    /// Every store this session reads: the opened dataset and each added layer's own root.
    pub fn dataset_roots(&self) -> Vec<PathBuf> {
        self.dataset_source
            .cloned_root()
            .into_iter()
            .chain(
                self.layer_scene
                    .datasets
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
        self.layer_scene.timepoint_count()
    }

    pub fn timepoint(&self) -> u32 {
        self.layer_scene.timepoint()
    }

    /// Select a primary-image acquisition. Every other time-varying layer is
    /// selected by physical scene time, never by reusing this array index.
    pub fn set_timepoint(&mut self, timepoint: u32) -> Result<(), SessionError> {
        self.layer_scene.set_timepoint(timepoint)
    }

    pub fn set_time_selection_policy(
        &mut self,
        policy: TimeSelectionPolicy,
    ) -> Result<(), SessionError> {
        self.layer_scene.set_time_selection_policy(policy)
    }

    pub fn time_selection_policy(&self) -> TimeSelectionPolicy {
        self.layer_scene.time_selection_policy
    }

    /// Finest-level spatial calibration in XYZ order and the declared unit of each axis.
    pub fn spatial_calibration(&self) -> Result<([f64; 3], [Option<String>; 3]), SessionError> {
        self.dataset_source.spatial_calibration()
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

impl LocalSession {
    /// The number of source channels of one image layer, or `None` when the layer is absent or
    /// not an image. A cheap check for request validation: [`Self::layer_channels`] summarises
    /// every layer (cloning deformation fields and judging storage budgets), which cost ~0.1 s
    /// per chunk request in a 41-instance scene.
    pub fn image_layer_channel_count(&self, layer_id: LayerId) -> Option<usize> {
        self.annotation_scene
            .scene
            .layer(layer_id)
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.channels.len())
    }

    pub fn layer_channels(&self) -> Vec<LayerChannelSummary> {
        let transform = |value: LayerTransform| newvolim_protocol::LayerTransformValue {
            scale: value.scale,
            translation: value.translation,
            placement: value.placement.into(),
        };
        self.annotation_scene
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| {
                let source = self.layer_scene.datasets.get(&layer.id);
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
                    deformation: source.and_then(|source| source.deformation.clone()),
                    channels: layer
                        .channels
                        .iter()
                        .enumerate()
                        .map(|(source_index, state)| ChannelSummary {
                            source_index: u32::try_from(source_index)
                                .expect("an in-memory channel index fits the wire contract"),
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
        let (_, metadata) = self.layer_dataset(layer_id)?;
        let level_count = metadata
            .multiscales
            .first()
            .map(|multiscale| multiscale.datasets.len())
            .unwrap_or(0);
        let view = self.chunk_view();
        let sources = (0..level_count as u32)
            .map(|level| view.layer_level_source(layer_id, level))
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
            .annotation_scene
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
                    .annotation_scene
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
        self.layer_scene
            .set_layer_visible(&mut self.annotation_scene.scene, layer_id, visible)
    }

    /// Remove one added image instance. The primary image is the coordinate/navigation anchor
    /// and cannot be removed from its own dataset session.
    pub fn remove_image_layer(&mut self, layer_id: LayerId) -> Result<(), SessionError> {
        self.layer_scene
            .remove_image_layer(&mut self.annotation_scene.scene, layer_id)
    }

    /// Move an image one position in image compositing order. Non-image scene overlays retain
    /// their own ordering and identity.
    pub fn move_image_layer(
        &mut self,
        layer_id: LayerId,
        direction: i8,
    ) -> Result<(), SessionError> {
        self.layer_scene
            .move_image_layer(&mut self.annotation_scene.scene, layer_id, direction)
    }

    /// Apply a presentation translation while preserving the dataset's authored scale. The
    /// source transform remains in the summary, making Reset exact and preventing cumulative
    /// rounding drift.
    pub fn set_image_layer_translation(
        &mut self,
        layer_id: LayerId,
        translation: [f64; 3],
    ) -> Result<(), SessionError> {
        self.layer_scene.set_image_layer_translation(
            &mut self.annotation_scene.scene,
            layer_id,
            translation,
        )
    }

    /// Apply proper physical placement after the immutable source calibration.
    /// Unlike the legacy translation setter, this never rewrites the authored origin.
    pub fn set_image_layer_placement<P>(
        &mut self,
        layer_id: LayerId,
        placement: P,
    ) -> Result<(), SessionError>
    where
        P: Into<newvolim_scene::RigidPlacement>,
    {
        self.layer_scene.set_image_layer_placement(
            &mut self.annotation_scene.scene,
            layer_id,
            placement.into(),
        )
    }

    /// Replace (or with `None`, remove) one image layer's B-spline displacement. Every accepted
    /// edit receives a new process-unique revision, the renderer cache authority.
    pub fn set_image_layer_deformation(
        &mut self,
        layer_id: LayerId,
        field: Option<newvolim_protocol::BSplineDisplacementV1>,
        origin: &str,
    ) -> Result<Option<newvolim_protocol::LayerDeformation>, SessionError> {
        if let Some(field) = field.as_ref() {
            field.validate().map_err(SessionError::LayerSource)?;
        }
        let dataset = self.layer_scene.datasets.get_mut(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("image layer {} has no dataset", layer_id.0))
        })?;
        dataset.deformation = field.map(|field| newvolim_protocol::LayerDeformation {
            revision: next_deformation_revision(),
            origin: origin.to_owned(),
            field,
        });
        Ok(dataset.deformation.clone())
    }

    /// Apply a user or API edit of one image layer's displacement through the fold limit
    /// ([`newvolim_protocol::BSPLINE_MAX_JACOBIAN_ENTRY`]): neighbour pairs beyond the limit are
    /// kept only where unchanged from the live field or the dataset sidecar, a single changed
    /// knot is clamped, and any other folding grid is rejected. Restored views and sidecars do
    /// not pass through here and are never altered.
    pub fn edit_image_layer_deformation(
        &mut self,
        layer_id: LayerId,
        field: Option<newvolim_protocol::BSplineDisplacementV1>,
    ) -> Result<Option<newvolim_protocol::LayerDeformation>, SessionError> {
        let Some(field) = field else {
            return self.set_image_layer_deformation(layer_id, None, "edited");
        };
        field.validate().map_err(SessionError::LayerSource)?;
        let dataset = self.layer_scene.datasets.get(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("image layer {} has no dataset", layer_id.0))
        })?;
        let current = dataset.deformation.as_ref().map(|current| &current.field);
        let sidecar = load_deformation_sidecar(&dataset.root).map(|sidecar| sidecar.field);
        let (field, _clamped) = field
            .admit_edit(current, sidecar.as_ref())
            .map_err(SessionError::LayerSource)?;
        self.set_image_layer_deformation(layer_id, Some(field), "edited")
    }

    /// Reload a layer's dataset sidecar, discarding live edits.
    pub fn reload_image_layer_deformation(
        &mut self,
        layer_id: LayerId,
    ) -> Result<Option<newvolim_protocol::LayerDeformation>, SessionError> {
        let dataset = self.layer_scene.datasets.get_mut(&layer_id).ok_or_else(|| {
            SessionError::LayerSource(format!("image layer {} has no dataset", layer_id.0))
        })?;
        dataset.deformation = load_deformation_sidecar(&dataset.root);
        Ok(dataset.deformation.clone())
    }

    /// Whether any image layer is visible with at least one enabled channel: when none is,
    /// renderers draw overlays alone. A layer whose channels are all disabled contributes
    /// nothing to a render plan, so it counts as hidden here.
    pub fn has_visible_image_layer(&self) -> bool {
        self.layer_scene
            .has_visible_image_layer(&self.annotation_scene.scene)
    }

    /// The narrow scene shape Palace's native scalar-volume raycaster can reproduce without
    /// flattening ROZT scene semantics. The server uses this as a capability check, never as a
    /// heuristic fallback. Up to four volume channels (and one timepoint) may come from multiple
    /// image roots with independent proper-rigid placements; Palace samples them in one physical
    /// ray march rather than blending completed images. Source geometries may differ, with
    /// equal pyramid level counts and common authored physical units. A lone channel may
    /// instead be an isosurface.
    pub fn palace_native_scalar_channels(&self) -> Option<Vec<PalaceNativeScalarChannel>> {
        let images = self.annotation_scene.scene.layers().iter().filter(|layer| {
            layer.kind == newvolim_scene::LayerKind::Image
                && layer.visible
                && self
                    .layer_scene
                    .datasets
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
        let mut pyramid_contract = None;
        for layer in images {
            let dataset = self.layer_scene.datasets.get(&layer.id)?;
            let source = self.layer_scene.sources.get(&layer.id)?;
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
            // Placed native DVR owns per-source dimensions, spacing and chunk geometry.
            // Its LOD table still uses a common stride: reject differing level counts
            // here rather than falling through to an invalid shader table.
            if source.multiscale_index != 0 {
                return None;
            }
            let multiscale = dataset.metadata.multiscales.first()?;
            let count = multiscale.datasets.len();
            // Palace reads authored spacing; unlike the portable scene it does not yet
            // normalize different authored units into the reference layer's units.
            let units = source.spatial_axes_xyz.map(|axis| {
                multiscale
                    .axes
                    .get(axis as usize)
                    .and_then(|axis| axis.unit.clone())
            });
            let contract = (count, units);
            if count == 0
                || pyramid_contract
                    .as_ref()
                    .is_some_and(|existing| existing != &contract)
            {
                return None;
            }
            pyramid_contract = Some(contract);
            // An identity field renders as an undeformed source (plain multiscale raycasting).
            let displacement = dataset
                .deformation
                .as_ref()
                .filter(|deformation| deformation.displaces())
                .map(|deformation| {
                    let unit = pyramid_contract
                        .as_ref()
                        .and_then(|(_, units)| units[0].clone())
                        .unwrap_or_else(|| "micrometer".into());
                    let unit_scale = match unit.trim().to_ascii_lowercase().as_str() {
                        "millimeter" | "millimetre" | "mm" => 1e-3,
                        "nanometer" | "nanometre" | "nm" => 1e3,
                        "meter" | "metre" | "m" => 1e-6,
                        _ => 1.0,
                    };
                    super::model::NativeDisplacement {
                        field: deformation.field.clone(),
                        // Authored origin (scene units equal authored units on this route).
                        physical_offset_xyz: std::array::from_fn(|axis| {
                            dataset.source_transform.translation[axis]
                                / dataset.scene_unit_scale[axis].max(f64::MIN_POSITIVE)
                        }),
                        unit_scale,
                    }
                });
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
                    displacement: displacement.clone(),
                });
                if selected.len() > newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS {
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
        self.layer_scene.set_channel_state(
            &mut self.annotation_scene.scene,
            layer_id,
            channel,
            state,
            enforce_renderer_limit,
        )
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
            .annotation_scene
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
                self.layer_scene
                    .datasets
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
                .annotation_scene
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
                let source_index = usize::try_from(channel.source_index).map_err(|_| {
                    SessionError::LayerSource(format!(
                        "image instance `{}` has an invalid channel index {}",
                        state.instance_id, channel.source_index
                    ))
                })?;
                if source_index >= layer.channels.len() || !channel_indexes.insert(source_index) {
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
        if enabled > newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS {
            return Err(SessionError::LayerSource(format!(
                "display state enables {enabled} image channels; at most {} fit the renderer",
                newvolim_protocol::MAX_ENABLED_IMAGE_CHANNELS
            )));
        }

        let mut next = self.clone();
        // Disable first so exchanging channels across images never observes a transient fifth.
        for layer_id in &image_layers {
            let channel_count = next
                .annotation_scene
                .scene
                .layer(*layer_id)
                .expect("validated image layer exists")
                .channels
                .len();
            for index in 0..channel_count {
                let mut channel = next
                    .annotation_scene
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
                let source_index = usize::try_from(desired.source_index).map_err(|_| {
                    SessionError::LayerSource(format!(
                        "image instance `{}` has an invalid channel index {}",
                        state.instance_id, desired.source_index
                    ))
                })?;
                let mut channel = next
                    .annotation_scene
                    .scene
                    .layer(layer_id)
                    .expect("validated image layer exists")
                    .channels[source_index]
                    .clone();
                channel.enabled = desired.enabled;
                channel.color_srgb = desired.color_srgb;
                channel.window = ChannelWindow::new(desired.window[0], desired.window[1])
                    .expect("window was validated");
                channel.opacity = desired.opacity;
                channel.inverted = desired.inverted;
                next.set_channel_state(layer_id, source_index, channel)?;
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
            .annotation_scene
            .scene
            .layers()
            .iter()
            .filter(|layer| layer.kind == newvolim_scene::LayerKind::Image)
            .map(|layer| layer.id)
            .collect::<Vec<_>>();
        for id in image_layers {
            let layer = self
                .annotation_scene
                .scene
                .layer_mut(id)
                .expect("image layer still exists");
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
        self.dataset_source.clamp_crosshair_xyz(requested)
    }

    /// Physical horizontal-to-vertical aspect ratios for the linked XY, XZ, and YZ panes.
    /// A non-axis-aligned or incomplete NGFF transform deliberately falls back to square pixels:
    /// the legacy Palace slice route remains usable while the portable route is restricted to
    /// its explicitly axis-aligned admission contract.
    pub fn orthogonal_physical_aspect_ratios(&self) -> [f64; 3] {
        self.dataset_source.orthogonal_physical_aspect_ratios()
    }
}
impl LocalSession {
    pub fn annotation_voxel_points(
        &self,
        annotation: &Annotation,
    ) -> Result<Vec<[u64; 3]>, SessionError> {
        self.annotation_scene
            .annotation_voxel_points(&self.dataset_source, annotation)
    }

    pub fn remove_annotation(&mut self, id: AnnotationId) -> Result<Annotation, SessionError> {
        let removed = self.annotation_scene.remove_annotation(id)?;
        self.refresh_annotation_overlays();
        Ok(removed)
    }

    pub fn export_annotations(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), SessionError> {
        self.annotation_scene
            .export_annotations(&self.dataset_source, path)
    }

    pub fn import_annotations(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), SessionError> {
        self.annotation_scene
            .import_annotations(&self.dataset_source, path)?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    pub fn merge_annotations(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<(), SessionError> {
        self.annotation_scene
            .merge_annotations(&self.dataset_source, path)?;
        self.refresh_annotation_overlays();
        Ok(())
    }

    #[cfg(test)]
    pub fn add_point_annotation_physical(
        &mut self,
        label: impl Into<String>,
        physical: [f64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation = self
            .annotation_scene
            .add_point_annotation_physical(label, physical)?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_point_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_xyz: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation =
            self.annotation_scene
                .add_point_annotation(&self.dataset_source, label, voxel_xyz)?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_polygon_annotation(
        &mut self,
        label: impl Into<String>,
        voxel_points: impl IntoIterator<Item = [u64; 3]>,
    ) -> Result<Annotation, SessionError> {
        let annotation = self.annotation_scene.add_polygon_annotation(
            &self.dataset_source,
            label,
            voxel_points,
        )?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_rectangle_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation = self.annotation_scene.add_rectangle_annotation(
            &self.dataset_source,
            label,
            first,
            opposite,
        )?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn add_ellipse_annotation(
        &mut self,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let annotation = self.annotation_scene.add_ellipse_annotation(
            &self.dataset_source,
            label,
            first,
            opposite,
        )?;
        self.refresh_annotation_overlays();
        Ok(annotation)
    }

    pub fn annotations(&self) -> &[Annotation] {
        self.annotation_scene.scene.annotations()
    }

    pub fn annotation_primitives(&self) -> &AnnotationPrimitiveBatch {
        &self.annotation_scene.overlays
    }

    /// Semantic projections which intentionally do not enter the expanded scene-object list.
    pub fn authored_annotation_primitives(&self) -> &AnnotationPrimitiveBatch {
        &self.annotation_scene.authored_overlays
    }

    pub fn world_graph_annotations(&self) -> Option<&palace_frame::NativeWorldAnnotationPacket> {
        self.annotation_scene.native_world.as_ref()
    }

    /// Whether a primitive span is handled by the native world-annotation packet.
    /// Authored trace graphs are parallel scene primitives, not legacy annotation objects.
    pub fn uses_native_world_annotations(&self, id: AnnotationId) -> bool {
        self.graph_volume_mode(id).is_some()
            || (!self.is_landmark_annotation(id)
                && self
                    .annotation_scene
                    .authored_overlays
                    .spans()
                    .iter()
                    .any(|span| {
                        span.annotation_id() == id
                            && self
                                .annotation_scene
                                .authored_overlays
                                .primitives_for(*span)
                                .is_some_and(|primitives| {
                                    primitives.iter().all(|primitive| {
                                        !matches!(primitive, OverlayPrimitive::Triangle { .. })
                                    })
                                })
                    }))
    }

    /// Replace the on-top vector overlay (`None` or no segments removes it).
    pub fn set_top_overlay(&mut self, overlay: Option<newvolim_protocol::TopOverlay>) {
        self.top_overlay = overlay.filter(|o| !o.segments.is_empty()).map(Arc::new);
    }

    /// The on-top vector overlay, if any.
    pub fn top_overlay(&self) -> Option<&newvolim_protocol::TopOverlay> {
        self.top_overlay.as_deref()
    }

    /// Whether frames carry projected primitives: annotations on the projected path or the
    /// on-top overlay.
    pub fn has_projected_overlays(&self) -> bool {
        self.has_projected_annotation_fallback() || self.top_overlay.is_some()
    }

    /// Triangles and landmark glyphs retain their projected path. Native graph eligibility
    /// must use the same span authority as packet construction and projection filtering.
    pub fn has_projected_annotation_fallback(&self) -> bool {
        self.annotation_scene
            .overlays
            .spans()
            .iter()
            .any(|span| !self.uses_native_world_annotations(span.annotation_id()))
    }

    /// Copy a revision-keyed, already validated annotation binding without rebuilding geometry.
    /// Image layers and camera/display state remain owned by `self`; only the annotation lane and
    /// its derived immutable packets are shared.
    pub fn install_prepared_annotation_binding(&mut self, prepared: &LocalSession) {
        self.annotation_scene
            .scene
            .replace_annotations_shared(prepared.annotation_scene.scene.shared_annotations());
        self.annotation_scene.next_id = prepared.annotation_scene.next_id;
        self.annotation_scene.landmark_ids = prepared.annotation_scene.landmark_ids.clone();
        self.annotation_scene.graph_volume_modes =
            prepared.annotation_scene.graph_volume_modes.clone();
        self.annotation_scene.source_ids = prepared.annotation_scene.source_ids.clone();
        self.annotation_scene.instance_owners = prepared.annotation_scene.instance_owners.clone();
        self.annotation_scene.authored_overlays =
            prepared.annotation_scene.authored_overlays.clone();
        self.annotation_scene.overlays = prepared.annotation_scene.overlays.clone();
        self.annotation_scene.native_world = prepared.annotation_scene.native_world.clone();
        self.annotation_scene.portable_world = prepared.annotation_scene.portable_world.clone();
        self.annotation_scene.portable_mesh = prepared.annotation_scene.portable_mesh.clone();
        self.annotation_scene.mesh_pick = prepared.annotation_scene.mesh_pick.clone();
    }

    pub(super) fn refresh_annotation_overlays(&mut self) {
        const STYLE: OverlayStyle = OverlayStyle {
            point_radius: 0.5,
            line_radius: 0.25,
        };
        let scene_batch =
            annotation_primitive_batch(self.annotation_scene.scene.annotations(), STYLE)
                .expect("Scene stores only validated annotations");
        let mut combined = AnnotationPrimitiveBatchBuilder::with_source_capacity(
            scene_batch.spans().len() + self.annotation_scene.authored_overlays.spans().len(),
        );
        combined.append_batch(&scene_batch);
        combined.append_batch(&self.annotation_scene.authored_overlays);
        self.annotation_scene.overlays = Arc::new(combined.finish());
        self.annotation_scene.native_world = self.build_world_graph_annotations();
        self.annotation_scene.portable_world = self.build_portable_world_annotations();
    }

    /// Marker/mask compatibility path keeps their established before-annotation ordering.
    pub fn with_deferred_portable_annotations(&self) -> Self {
        let mut result = self.clone();
        result.annotation_scene.defer_portable_fusion = true;
        result
    }
    pub fn portable_annotation_fusion_enabled(&self) -> bool {
        !self.annotation_scene.defer_portable_fusion
    }

    pub fn with_prepared_scene_overlay(
        &self,
        packet: palace_core::gpu::scene_overlay::SceneOverlayPacket,
    ) -> Self {
        let mut result = self.clone();
        result.annotation_scene.prepared_overlay = Some(Arc::new(packet));
        result
    }
    pub fn prepared_scene_overlay(
        &self,
    ) -> Option<&palace_core::gpu::scene_overlay::SceneOverlayPacket> {
        self.annotation_scene.prepared_overlay.as_deref()
    }

    pub fn portable_world_annotations(
        &self,
    ) -> Option<&palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        self.annotation_scene.portable_world.as_ref()
    }

    pub fn portable_world_mesh(
        &self,
    ) -> Option<&palace_core::gpu::world_mesh::IndexedWorldMeshPacket> {
        self.annotation_scene.portable_mesh.as_ref()
    }

    pub(super) fn build_portable_world_annotations(
        &self,
    ) -> Option<palace_core::gpu::world_annotation::WorldAnnotationPacket> {
        use palace_core::gpu::world_annotation::{
            WorldAnnotationPacket, LANDMARK_GLYPH, SCREEN_RADIUS, SHOW_THROUGH_VOLUME,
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
        for span in self.annotation_scene.overlays.spans() {
            let id = u32::try_from(span.annotation_id().0.checked_add(1)?).ok()?;
            let show = self.graph_volume_mode(span.annotation_id()) == Some(true)
                || span.draw_through_volume();
            let Some(primitives) = self.annotation_scene.overlays.primitives_for(*span) else {
                continue;
            };
            for primitive in primitives {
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
                let graph_centerline =
                    self.graph_volume_mode(span.annotation_id()).is_some() && kind != 3;
                let radius = if graph_centerline {
                    if kind == 1 {
                        newvolim_render::TRACE_GRAPH_NODE_SCREEN_RADIUS
                    } else {
                        newvolim_render::TRACE_GRAPH_LINE_SCREEN_RADIUS
                    }
                } else {
                    radius
                };
                let flags = kind
                    | if graph_centerline { SCREEN_RADIUS } else { 0 }
                    | if show { SHOW_THROUGH_VOLUME } else { 0 }
                    | if kind == 1 && self.is_landmark_annotation(span.annotation_id()) {
                        LANDMARK_GLYPH
                    } else {
                        0
                    };
                let color = u32::from_be_bytes([
                    ((1. - span.opacity()) * 255.).round() as u8,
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
        let calibration = self.portable_level_transform(0).ok()?;
        let physical_zyx = |position: [f64; 3]| {
            // Placed secondary annotations legitimately lie outside the primary array.
            // Convert coordinates without the primary-array picking bounds check;
            // clipping belongs to the world renderer, not packet admission.
            let [x, y, z] = calibration.world_to_voxel(position);
            Some([
                z as f32 * spacing_zyx[0],
                y as f32 * spacing_zyx[1],
                x as f32 * spacing_zyx[2],
            ])
        };
        let mut words = Vec::new();
        let mut count = 0_u32;
        for span in self.annotation_scene.overlays.spans() {
            if !self.uses_native_world_annotations(span.annotation_id()) {
                continue;
            }
            let show_through = self.graph_volume_mode(span.annotation_id()) == Some(true)
                || span.draw_through_volume();
            let renderer_id = span
                .annotation_id()
                .0
                .checked_add(1)
                .and_then(|id| u32::try_from(id).ok())?;
            let transparency = ((1.0 - span.opacity()) * 255.0).round() as u8;
            let Some(primitives) = self.annotation_scene.overlays.primitives_for(*span) else {
                continue;
            };
            for primitive in primitives {
                let (kind, color, radius, a, b) = match *primitive {
                    OverlayPrimitive::Point {
                        center,
                        color_srgb,
                        radius,
                    } => (1_u32, color_srgb, radius, center, center),
                    OverlayPrimitive::Segment {
                        start,
                        end,
                        color_srgb,
                        radius,
                    } => (2_u32, color_srgb, radius, start, end),
                    // Typed trace graphs expand only to points and segments. Other physical
                    // annotations remain on the projected fallback path.
                    OverlayPrimitive::Triangle { .. } => continue,
                };
                let a = physical_zyx(a)?;
                let b = physical_zyx(b)?;
                let graph_centerline = self.graph_volume_mode(span.annotation_id()).is_some();
                let radius = if graph_centerline {
                    if kind == 1 {
                        newvolim_render::TRACE_GRAPH_NODE_SCREEN_RADIUS
                    } else {
                        newvolim_render::TRACE_GRAPH_LINE_SCREEN_RADIUS
                    }
                } else {
                    radius
                };
                let flags =
                    kind | if graph_centerline {
                        palace_core::gpu::world_annotation::SCREEN_RADIUS
                    } else {
                        0
                    } | if show_through {
                        palace_core::gpu::world_annotation::SHOW_THROUGH_VOLUME
                    } else {
                        0
                    };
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
        if annotations
            .iter()
            .any(|annotation| matches!(annotation.geometry, AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_)))
        {
            return Err(SessionError::Annotation(
                "external mesh annotations require an authorized dataset asset source".into(),
            ));
        }
        self.install_registered_surfaces(annotations)
    }

    pub(in crate::session) fn install_registered_surfaces(
        &mut self,
        annotations: Vec<Annotation>,
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .annotation_scene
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
                || !matches!(
                    item.geometry,
                    AnnotationGeometry::TriangleMesh { .. } | AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_)
                )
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
        self.annotation_scene
            .scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.refresh_annotation_overlays();
        self.annotation_scene.portable_mesh = None;
        self.annotation_scene.mesh_pick = None;
        Ok(())
    }

    /// Project authored level-zero annotations into this session's physical scene. The authoring
    /// model remains authoritative; the scene is an immutable, cacheable display projection.
    pub fn set_authored_annotations(
        &mut self,
        items: &[AuthoredAnnotation],
    ) -> Result<(), SessionError> {
        let mut next_annotations = self
            .annotation_scene
            .scene
            .annotations()
            .iter()
            .filter(|annotation| annotation.id.0 >= (1_u64 << 31))
            .cloned()
            .collect::<Vec<_>>();
        self.annotation_scene.landmark_ids = Arc::new(HashSet::new());
        self.annotation_scene.graph_volume_modes = Arc::new(HashMap::new());
        self.annotation_scene.source_ids = Arc::new(HashMap::new());
        self.annotation_scene.instance_owners = Arc::new(HashMap::new());
        let mut authored_overlays =
            AnnotationPrimitiveBatchBuilder::with_source_capacity(items.len());
        let mut next_id = 0_u64;
        for item in items {
            match item.content() {
                AnnotationContent::Box3d(bounds) => {
                    bounds.validate().map_err(SessionError::Annotation)?;
                    let mut corners = [[0.; 3]; 8];
                    for (slot, point) in corners.iter_mut().zip(bounds.corners()) { *slot = self.voxel_point_physical_f64(point)?; }
                    let geometries = newvolim_scene::authoring::box3d::EDGES.map(|(a,b)| AnnotationGeometry::Polyline(vec![corners[a],corners[b]]));
                    let id = AnnotationId(next_id);
                    authored_overlays.append_source(id, geometries.iter(), item.effective_color().unwrap_or([255,200,70]), 1.0, true, true,
                        OverlayStyle{point_radius:0.5,line_radius:0.25}).map_err(|e|SessionError::Annotation(e.to_string()))?;
                    Arc::make_mut(&mut self.annotation_scene.source_ids).insert(id,item.id);
                    next_id += 1;
                    continue;
                }
                AnnotationContent::Graph(graph) => {
                    let geometries =
                        newvolim_scene::graph_annotation::physical_geometry(graph, |p| {
                            self.voxel_point_physical_f64(p).map_err(|e| e.to_string())
                        })
                        .map_err(SessionError::Annotation)?;
                    if next_id >= (1_u64 << 31) {
                        return Err(SessionError::Annotation(
                            "trace display ID namespace exhausted".into(),
                        ));
                    }
                    let id = AnnotationId(next_id);
                    authored_overlays
                        .append_source(
                            id,
                            geometries.iter(),
                            item.effective_color().unwrap_or([51, 230, 255]),
                            1.0,
                            graph.show_through_volume,
                            true,
                            OverlayStyle {
                                point_radius: 0.5,
                                line_radius: 0.25,
                            },
                        )
                        .map_err(|error| SessionError::Annotation(error.to_string()))?;
                    Arc::make_mut(&mut self.annotation_scene.source_ids).insert(id, item.id);
                    Arc::make_mut(&mut self.annotation_scene.graph_volume_modes)
                        .insert(id, graph.show_through_volume);
                    next_id += 1;
                    continue;
                }
                AnnotationContent::Landmark(landmark) => {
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
                    Arc::make_mut(&mut self.annotation_scene.source_ids)
                        .insert(AnnotationId(next_id), item.id);
                    Arc::make_mut(&mut self.annotation_scene.landmark_ids)
                        .insert(AnnotationId(next_id));
                    next_id = next_id.checked_add(1).ok_or_else(|| {
                        SessionError::Annotation("annotation IDs exhausted".into())
                    })?;
                    continue;
                }
                AnnotationContent::Geometry(_) => {}
            }
            let frame = item.orthogonal_plane.frame();
            let cut_axis = frame.cut.index();
            let shape_cut = self
                .dataset_source
                .voxel_shape_xyz()
                .map(|shape| shape[cut_axis])
                .unwrap_or(0);
            if item.plane.z < 0 || item.plane.z as u64 >= shape_cut {
                continue;
            }
            let cut = item.plane.z as f64 + 0.5;
            let end_plane = (item.plane.z as u64 + item.z_extent as u64).min(shape_cut - 1);
            let end_cut = end_plane as f64 + 0.5;
            for geometry in std::iter::once(&item.geometry).chain(item.nucleus.iter()) {
                let mut display = self.authored_scene_geometry(geometry, frame, cut)?;
                if end_cut > cut {
                    display.extend(self.authored_scene_geometry(geometry, frame, end_cut)?);
                    display.extend(self.authored_span_connectors(geometry, frame, cut, end_cut)?);
                }
                for geometry in display {
                    Arc::make_mut(&mut self.annotation_scene.source_ids)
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
        self.annotation_scene
            .scene
            .replace_annotations(next_annotations)
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.annotation_scene.authored_overlays = Arc::new(authored_overlays.finish());
        self.refresh_annotation_overlays();
        self.annotation_scene.next_id = next_id;
        Ok(())
    }

    pub fn source_annotation_id(&self, id: AnnotationId) -> Option<u64> {
        self.annotation_scene.source_ids.get(&id).copied()
    }

    pub fn instance_annotation_owners(
        &self,
    ) -> &HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner> {
        &self.annotation_scene.instance_owners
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
        primitives: super::InstanceAnnotationPrimitives,
    ) -> Result<(), SessionError> {
        let (primitive_batch, primitive_owners) = primitives.into_parts();
        if primitive_batch.spans().iter().any(|span| {
            span.annotation_id().0 < items.len() as u64 || span.annotation_id().0 >= (1u64 << 31)
        }) {
            return Err(SessionError::Annotation(
                "placed primitive IDs overlap scene annotations".into(),
            ));
        }
        let mut next_annotations = self
            .annotation_scene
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
        self.annotation_scene
            .scene
            .replace_annotations(next_annotations)
            .map_err(|e| SessionError::Annotation(e.to_string()))?;
        self.annotation_scene.landmark_ids = Arc::new(landmarks);
        for span in primitive_batch.spans() {
            let id = span.annotation_id();
            let owner = &primitive_owners[&id];
            sources.insert(id, owner.annotation_id);
            graph_modes.insert(id, span.draw_through_volume());
        }
        owners.extend(primitive_owners);
        self.annotation_scene.graph_volume_modes = Arc::new(graph_modes);
        self.annotation_scene.source_ids = Arc::new(sources);
        self.annotation_scene.instance_owners = Arc::new(owners);
        self.annotation_scene.authored_overlays = Arc::new(primitive_batch);
        self.refresh_annotation_overlays();
        Ok(())
    }

    /// Whether a renderer annotation was created from a typed landmark observation.
    pub fn has_embedded_graph_annotations(&self) -> bool {
        self.annotation_scene
            .graph_volume_modes
            .values()
            .any(|mode| !mode)
    }

    pub fn graph_volume_mode(&self, id: AnnotationId) -> Option<bool> {
        self.annotation_scene.graph_volume_modes.get(&id).copied()
    }

    pub fn is_landmark_annotation(&self, id: AnnotationId) -> bool {
        self.annotation_scene.landmark_ids.contains(&id)
    }

    /// A Z-spanning authored shape becomes two planar end caps and vertical edges in the 3D
    /// overlay. A long freehand path uses sampled vertical edges to keep the projected packet
    /// bounded independently of the number of Z slices it covers.
    pub(super) fn authored_span_connectors(
        &self,
        geometry: &AuthoredGeometry,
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

    pub(super) fn authored_scene_geometry(
        &self,
        geometry: &AuthoredGeometry,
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
            AuthoredGeometry::Point(point) => {
                out.push(AnnotationGeometry::Point(physical(*point)?))
            }
            AuthoredGeometry::MultiPoint(points) => {
                for point in points {
                    out.push(AnnotationGeometry::Point(physical(*point)?));
                }
            }
            AuthoredGeometry::LineString(points) => {
                if points.len() >= 2 {
                    out.push(AnnotationGeometry::Polyline(line(points)?));
                }
            }
            AuthoredGeometry::MultiLineString(lines) => {
                for points in lines {
                    if points.len() >= 2 {
                        out.push(AnnotationGeometry::Polyline(line(points)?));
                    }
                }
            }
            AuthoredGeometry::Polygon(rings) => {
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
            AuthoredGeometry::MultiPolygon(polygons) => {
                for rings in polygons {
                    out.extend(self.authored_scene_geometry(
                        &AuthoredGeometry::Polygon(rings.clone()),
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
            .dataset_source
            .metadata()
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
}
