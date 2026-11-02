use super::{
    annotation_overlay, assemble_portable_xyz_tiles, assess_storage, blockflow_dtype,
    chunk_address, default_publication, fs, image_layer_for_dataset, layer_timeline,
    level_transform, linear_chunk_index, local_source_identity, native_chunk_scalar,
    native_chunk_words, native_layer_descriptors, portable_axis_aligned_transform,
    portable_dimensions_xyz, portable_dtype_width, portable_native_bytes_xyz, portable_scalar_type,
    portable_words_xyz, read_array_info, read_array_region, read_dataset_metadata,
    scene_time_in_layer_units, scene_unit_conversion, select_timeline_index, Annotation,
    AnnotationDocument, AnnotationGeometry, AnnotationId, AnnotationOverlay, Arc, ArrayPolicy,
    AtomicU64, CachePublicationProof, ChannelState, ChannelSummary, ChannelWindow,
    ChunkTransportBudget, CoordinateTransformation, DatasetMetadata, DatasetPixels, DepthScale,
    HashMap, HashSet, ImageInstanceDisplayState, ImageLayerRenderRequest, LayerChannelSummary,
    LayerDataset, LayerId, LayerRenderLimits, LayerRenderPlan, LayerTransform, LevelGeometry,
    LoadedLocalChunk, LocalArrayFetcher, LocalLayerChunkPlan, LocalLayerRenderRequest,
    LocalOmeZarrSource, MetadataError, Mutex, NativeChunkScalar, NativeLayerDescriptor,
    NativePortableFrameInput, NativePortableSceneInput, NativePortableVolumeInput, Ordering,
    OverlayPrimitive, OverlayStyle, PackedPageKey, PalaceNativeScalarChannel, PalacePhysicalRay,
    Path, PathBuf, PickRay, PinnedDatasetVersion, PortableChannelTransfer, PortablePageSubmission,
    PortablePageUpload, PortableRendererContext, PortableScalarType, PortableSceneLayerInput,
    PortableVolumeChannel, QuPathAnnotation, QuPathGeometry, Region, Scene, SessionError,
    SessionPageCache, SessionSummary, SpatialChunkRegion, StorageBudget, TimeSelectionPolicy,
    ANNOTATION_DOCUMENT_VERSION, MAX_ANNOTATION_VERTICES, VIRTUAL_SPATIAL_AXIS,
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

mod renderer_context;

mod source_open;

mod layers_timeline;

mod annotations;

mod layer_plans;

mod page_cache;

mod chunk_io;

mod ray_context;

mod annotation_io;
