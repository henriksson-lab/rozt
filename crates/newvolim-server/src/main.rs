//! Frame service for authorized local datasets.
//!
//! This is intentionally bound to loopback by default and accepts only canonicalized paths below
//! explicitly configured roots. Remote stores, credentials, and multi-tenant authorization are
//! separate Stage-3/4 work; they must not be silently inferred from this local service.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

mod access_policy;
mod annotation_snapshot_store;
mod annotation_store;
mod auth_store;
mod batch_backend;
mod catalog_index;
mod collection_store;
mod dataset_identity;
mod dataset_version_store;
mod feature_store;
mod image_group;
mod inspect_job;
mod job_review;
mod job_store;
mod model_catalog;
mod movie_job;
mod movie_store;
mod physical_object_store;
mod pyramid_job;
mod render_planner;
mod sam_mask_store;
mod sam_worker;
mod source_chunk_service;
mod tracking;
mod upload_store;
mod vessel_tracing;
mod view_store;
use annotation_snapshot_store::AnnotationSnapshotStore;
use annotation_store::{
    AnnotationLayer, AnnotationSaveReport, AnnotationStore, RoiSaveReport, RoiTableSummary,
};
use auth_store::{AuthStore, Identity};
use batch_backend::SlurmBackendConfig;
use catalog_index::CatalogIndex;
use collection_store::{CollectionCatalog, CollectionQueryEngine};
use dataset_version_store::DatasetVersionStore;
use feature_store::FeatureStore;
use job_store::{DatasetPublication, JobOutputRoot, JobStore, ModelJobConfig};
use model_catalog::{BaseModelRuntime, ModelCatalog};
use movie_store::MovieStore;
use render_planner::{
    admit as admit_render_backend, composition_plan_after_backend, finish_composition,
    CompositionSemantic, ExecutedComposition, OverlayOwner, RenderBackend, RenderSemantics,
};
use sam_mask_store::SamMaskStore;
use sam_worker::{SamImage, SamWorker};
use upload_store::{UploadStore, UPLOAD_CHUNK_SIZE};
use view_store::ViewStore;

use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Extension, MatchedPath, Path as AxumPath, Query, State,
    },
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put, MethodRouter},
    Json, Router,
};

trait ContractRouterExt<S> {
    fn contract_route<R: newvolim_protocol::RouteContract>(self, handler: MethodRouter<S>) -> Self;
}

impl<S> ContractRouterExt<S> for Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    fn contract_route<R: newvolim_protocol::RouteContract>(self, handler: MethodRouter<S>) -> Self {
        self.route(R::PATH, handler)
    }
}
use base64::{engine::general_purpose::STANDARD, Engine};
use blockflow::sam::{apply_binary_mask_strokes, MaskRasterShape, Sam2Variant};
use bytes::Bytes;
use clap::{Parser, Subcommand, ValueEnum};
use newvolim_io::{read_array_info, read_dataset_metadata, LocalSourcePolicy};
use newvolim_portable::routes::scene_route_frame;
use newvolim_portable::{
    render_budget::is_unrenderable,
    routes::{
        composite_scene_overlays, demand_scene_plan, demand_scene_plan_only, empty_scene_frame,
        execute_scene_route_frame_for_display_with_markers, full_level_scene_inputs_fitting,
        palace_annotation_primitives, portable_orthogonal_slice_pngs_for_view,
        portable_plane_crop_rgba, portable_plane_line_profile, portable_plane_tile_png,
        portable_pyramid_shapes_xyz, portable_xy_crop_rgba, portable_xy_tile_png,
        rgba_over_black_rgb, source_chunk_plan_only, ChannelStateInput, ChannelStateInputExt,
        NativePortableDrawRequest, RouteRenderer,
    },
    session::{DatasetPixels, LayerChannelSummary, LocalSession, PortableRendererContext},
};
use newvolim_protocol::{
    decode_sam_mask_patch, encode_sam_preview_binary, encode_source_chunks_binary, endpoints,
    AccessClass, AnnotationLayerCreateRequest, AnnotationSnapshot, AnnotationSnapshotCreate,
    AnnotationSnapshotSummary, AuthSession, BinaryVolumeFrame, BuiltinJobDefinition,
    BulkImageMetadataPatchRequest, BulkImageMetadataPatchResponse, CatalogCreateDirectoryRequest,
    CatalogDirectoryList, CatalogMoveDatasetsRequest, CatalogScanMode, CatalogScanStatus,
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, ChannelEdit, CompatibilityIssue,
    CompatibleJobDefinition, CompatibleJobDefinitions, CompatibleJobDefinitionsRequest,
    CreateJobLaunchDraftRequest, DatasetCatalogMetadata, DatasetCompatibility, DatasetId,
    DatasetImageDescriptor, DatasetInputRef, DatasetKind, DatasetList, DatasetListEntry,
    DatasetLocator, DatasetRecord, DatasetVersion, FrameCacheTelemetry, FrameCodec, FrameProgress,
    FrameRenderer, FrameRequest, FrameSocketControlReply, FrameSocketRequest as SocketRequest,
    FrameTimings, ImageInstanceAddRequest, ImageInstanceDisplayStateRequest,
    ImageInstanceOrderEdit, ImageInstanceTransformEdit, ImageMetadataKeySummary,
    ImageMetadataPatchOperation, ImageMetadataPatchResult, ImageMetadataPatchStatus, JobBatchMode,
    JobBatchSubmission, JobBatchSubmissionResult, JobBatchSummary, JobCompatibilityRequest,
    JobCompatibilityResult, JobDefinitionContractSummary, JobDefinitionId, JobDefinitionVersion,
    JobDetail, JobEventPage, JobInputContract, JobInputSelection, JobLabelPreviewSummary,
    JobLaunchDraft, JobLogSlice, JobNotification, JobNotificationReason, JobOutputContract,
    JobOutputRootSummary, JobOutputTarget, JobRunProgress, JobSubmission, JobSummary,
    LabelTileQuery, LayerVisibility, LoginRequest, ModelAliasRequest, ModelArchiveRequest,
    ModelTrainingScope, MovieProject, MovieProjectCreate, MovieProjectSummary, MovieProjectUpdate,
    MovieRenderJobPayload, ObjectOverlayRequest, ObjectsQuery, OperationPolicy, OrthogonalPlane,
    PatchJobLaunchDraftRequest, PlateDetail, PlateField, PlateListEntry, PlateTrackingResult,
    PlateWell, RenderView, RequestedOutputPlacement, ResolvedDatasetBindings, SamAcceptMode,
    SamAcceptRequest, SamAcceptResponse, SamMaskCandidate, SamMaskMode, SamMaskSessionCreate,
    SamMaskSessionState, SamMaskShape, SamMaskStroke, SamPreviewRequest, SamPreviewResponse,
    SamPromptSet, SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationRequest,
    SamPropagationStatus, SamRleMask, SamWorkArea, SamWorkAreaCreate, SamWorkAreaImageRecipe,
    SamWorkAreaPublishedResult, SamWorkAreaUpdate, SceneChunksRequest, SceneSettings,
    SegmentationDimensionality, SegmentationModelRevision, SegmentationPromptCapability,
    SegmentationTaskKind, SelectedLabel3dRequest, SourceChunkScalar, SourcePlaneChunksRequest,
    TileDisplayRecipe, TrainSamDecoderJobPayload, UploadCreateRequest, UploadSessionSummary,
    VolumeRenderIntent, MAX_SAM_MASK_PATCH_BYTES, SAM_MASK_PATCH_CONTENT_TYPE,
    SAM_PREVIEW_BINARY_CONTENT_TYPE,
};
use newvolim_render::{ColorEncoding, ColorFormat, DepthAttachment, PhysicalExtent, RenderTarget};
use newvolim_residency::points::MarkerSet;
use newvolim_scene::{qupath::Annotation as QuPathAnnotation, qupath_geojson, LayerId};
use palace_frame::{
    render_local_zarr_orthogonal_at_png, render_local_zarr_with_camera_attachments, CameraControls,
    FrameSize, NativeMaskVolume, NativeProjectedMarker, PersistentFrameRenderer,
    PersistentRefineResult, PersistentRenderResult, ProgressiveFramePolicy, ScalarPlacement,
    ScalarRenderMode, ScalarTransfer, ScalarVolumeSelection, ScalarVolumeSource,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tokio_util::io::ReaderStream;
use tower_http::{
    compression::{CompressionLayer, CompressionLevel},
    cors::CorsLayer,
    services::ServeDir,
    set_header::SetResponseHeaderLayer,
};

/// Bounds a single unauthenticated loopback frame request before it reaches the renderer.
const MAX_FRAME_PIXELS: u64 = 16 * 1024 * 1024;

/// There is still only one non-cancellable Palace render at a time, but one noisy WebSocket
/// client must not evict another client's newest pending view. Bound the number of independently
/// retained sessions so this protection cannot become an unbounded queue.
const MAX_PENDING_SESSIONS: usize = 8;
const PENDING_SESSION_LIMIT_MESSAGE: &str = "render session queue is full; retry the newest view";
static MOVIE_THUMBNAIL_RENDER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SCIENTIFIC_SESSION_STORE: OnceLock<SessionStore> = OnceLock::new();

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Loopback-only default. Do not expose this service beyond a trusted boundary without an
    /// authentication, tenancy, audit, and remote-source policy.
    #[arg(long, default_value = "127.0.0.1:9876")]
    bind: SocketAddr,

    /// CPU bytes reserved for the long-lived Palace native renderer cache.
    #[arg(long, default_value_t = 512 * 1024 * 1024_usize)]
    palace_cpu_cache_bytes: usize,

    /// GPU bytes reserved for the long-lived Palace native renderer cache.
    #[arg(long, default_value_t = 512 * 1024 * 1024_u64)]
    palace_gpu_cache_bytes: u64,

    /// Maximum number of Palace dataset operator graphs retained by the render worker.
    #[arg(long, default_value_t = 32)]
    palace_cached_datasets: usize,

    /// Palace Vulkan device index used by the persistent render worker. Repeat or provide a
    /// comma-separated list to admit several devices; one device avoids unused per-device caches.
    #[arg(long, value_delimiter = ',', default_value = "0")]
    palace_device: Vec<usize>,

    /// A filesystem root that clients may request datasets below. Repeat for multiple roots.
    #[arg(long)]
    allow_root: Vec<PathBuf>,

    /// Named Zarr dataset made available to frame and browser chunk clients as `name`. The path
    /// must be contained by an `--allow-root`. Repeat for multiple datasets.
    #[arg(long, value_name = "NAME=PATH")]
    dataset: Vec<String>,

    /// Recursively discover OME-Zarr image groups below this directory. The directory must be
    /// contained by an `--allow-root`. Repeat to scan multiple directory trees.
    #[arg(long, value_name = "DIR")]
    dataset_dir: Vec<PathBuf>,

    /// Named local catalog source. The directory is scanned recursively like `--dataset-dir`,
    /// while the stable ID and display name identify its tab in the browser. Repeat as needed.
    #[arg(long, value_name = "ID=DIR")]
    catalog_source: Vec<String>,

    /// Recursively discover `*.rozt-analysis/collection.json` artifacts below this directory.
    /// Repeat for multiple shared or project-specific analysis roots. When omitted, dataset and
    /// job-output roots are scanned for collections as well.
    #[arg(long, value_name = "DIR")]
    analysis_root: Vec<PathBuf>,

    /// Explicit browser origins allowed to read configured chunk datasets. Omit for same-origin
    /// use; wildcard CORS is never enabled by this service.
    #[arg(long)]
    cors_origin: Vec<HeaderValue>,

    /// Directory holding the built web page (the Trunk `dist/` of `newvolim-ui`). When given,
    /// the page is served at `/` from the same origin as the API, so a browser needs one port
    /// and no `--cors-origin`. API routes take precedence over files.
    #[arg(long, value_name = "DIR")]
    page_dir: Option<PathBuf>,

    /// Writable location for review overlays. Defaults to the platform user state directory,
    /// allowing source datasets to remain read-only.
    #[arg(long, value_name = "DIR")]
    state_dir: Option<PathBuf>,

    /// Durable job manifests, logs, and progress. Jobs remain here until explicitly cleared.
    #[arg(long, value_name = "DIR")]
    job_dir: Option<PathBuf>,

    /// Named server-controlled root for separate job outputs. Repeat as ID=DIR. The directory
    /// must be under an --allow-root and is included in dataset discovery.
    #[arg(long, value_name = "ID=DIR")]
    job_output_root: Vec<String>,

    /// Permit configured job-output paths to traverse pre-existing symbolic links. Disabled by
    /// default so browser-submitted relative paths remain beneath the selected physical root.
    #[arg(long)]
    allow_job_output_symlinks: bool,

    /// Fixed local compute-profile memory ceiling passed to jobs and cache planners.
    #[arg(long, default_value_t = 8 * 1024 * 1024 * 1024_u64)]
    job_max_memory_per_node: u64,

    /// CPU count recorded in the fixed local compute profile and exposed to job planners.
    #[arg(long, default_value_t = 1)]
    job_cpus_per_node: u32,

    /// GPU count reserved by the fixed local compute profile.
    #[arg(long, default_value_t = 0)]
    job_gpus_per_node: u32,

    /// Optional GPU kind recorded in job provenance.
    #[arg(long)]
    job_gpu_kind: Option<String>,

    /// Fixed wall-time ceiling in seconds recorded in every job manifest.
    #[arg(long, default_value_t = 86_400)]
    job_wall_time_seconds: u64,

    /// Fixed scratch-space allowance recorded in every job manifest.
    #[arg(long, default_value_t = 0)]
    job_scratch_bytes: u64,

    /// Maximum number of local job processes admitted at once.
    #[arg(long, default_value_t = 2)]
    job_local_concurrency: usize,

    /// Total memory available to concurrently running local jobs. Defaults to the per-job ceiling
    /// multiplied by --job-local-concurrency.
    #[arg(long)]
    job_local_total_memory: Option<u64>,

    /// Total GPUs available for ownership admission by local jobs. Defaults to
    /// --job-gpus-per-node.
    #[arg(long)]
    job_local_gpu_capacity: Option<u32>,

    /// Execute non-embedded batch jobs locally or submit them to a configured SLURM cluster.
    #[arg(long, value_enum, default_value_t = JobBackendChoice::LocalProcess)]
    job_backend: JobBackendChoice,

    #[arg(long, value_name = "FILE")]
    slurm_runner: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_sbatch: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_squeue: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_sacct: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_scancel: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    slurm_scontrol: Option<PathBuf>,
    #[arg(long)]
    slurm_cluster: Option<String>,
    #[arg(long)]
    slurm_partition: Option<String>,
    #[arg(long)]
    slurm_account: Option<String>,
    #[arg(long)]
    slurm_qos: Option<String>,
    #[arg(long, value_name = "FILE")]
    slurm_script_preamble: Option<PathBuf>,
    #[arg(long, default_value_t = 2_000)]
    slurm_poll_interval_ms: u64,

    /// Require login for API and WebSocket access. Authentication is disabled by default.
    #[arg(long, value_enum, default_value_t = AuthMode::Off)]
    auth: AuthMode,

    /// SQLite user/session database. Also used by the `users` administration commands.
    #[arg(long, value_name = "FILE")]
    auth_db: Option<PathBuf>,

    /// Mark the session cookie Secure. Enable when ROZT is served over HTTPS.
    #[arg(long)]
    secure_cookie: bool,

    #[arg(long, default_value_t = 24)]
    session_lifetime_hours: u64,

    /// SAM2.1 Hiera Tiny checkpoint. When omitted, the inspectable development predictor is used.
    #[arg(long, value_name = "FILE")]
    sam_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Small checkpoint.
    #[arg(long, value_name = "FILE")]
    sam2_small_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Base+ checkpoint.
    #[arg(long, value_name = "FILE")]
    sam2_base_plus_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Large checkpoint.
    #[arg(long, value_name = "FILE")]
    sam2_large_checkpoint: Option<PathBuf>,

    /// Native SAM1 ViT-B or micro-sam ViT-B checkpoint (`.safetensors` or PyTorch `.pt`).
    #[arg(long, value_name = "FILE")]
    sam1_checkpoint: Option<PathBuf>,

    /// Configured Cellpose OME-Zarr executable; requires --cellpose-model.
    #[arg(long, value_name = "FILE", requires = "cellpose_model")]
    cellpose_job_executable: Option<PathBuf>,
    #[arg(long, value_name = "FILE", requires = "cellpose_job_executable")]
    cellpose_model: Option<PathBuf>,

    /// Configured StarDist OME-Zarr executable; requires --stardist-model.
    #[arg(long, value_name = "FILE", requires = "stardist_model")]
    stardist_job_executable: Option<PathBuf>,
    #[arg(long, value_name = "DIR", requires = "stardist_job_executable")]
    stardist_model: Option<PathBuf>,
    #[arg(long, value_name = "FILE", requires = "stardist_job_executable")]
    stardist_weights: Option<PathBuf>,

    /// Teresa registration executable used by the register-and-merge batch job.
    #[arg(long, value_name = "FILE")]
    registration_job_executable: Option<PathBuf>,

    /// Fixed release executable for bead-to-epithelium analysis jobs.
    #[arg(long, value_name = "FILE")]
    bead_job_executable: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum AuthMode {
    Off,
    Required,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum JobBackendChoice {
    LocalProcess,
    Slurm,
}

#[derive(Subcommand)]
enum Command {
    Users {
        #[command(subcommand)]
        command: UserCommand,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    Add {
        username: String,
        #[arg(long)]
        password_stdin: bool,
        /// The account may view data but not change it or run jobs.
        #[arg(long)]
        readonly: bool,
    },
    /// Make an account read-only, or with `--off` lift it.
    Readonly {
        username: String,
        #[arg(long)]
        off: bool,
    },
    /// The passwordless guest account the login page offers.
    Guest {
        #[command(subcommand)]
        command: GuestCommand,
    },
    SetPassword {
        username: String,
        #[arg(long)]
        password_stdin: bool,
    },
    Disable {
        username: String,
    },
    List,
}

#[derive(Subcommand)]
enum GuestCommand {
    /// Offer passwordless guest access (read-only unless `--writable`).
    Enable {
        #[arg(long)]
        writable: bool,
    },
    /// Stop offering guest access and end guest sessions.
    Disable,
}

fn sam2_revision(
    path: &Path,
    variant: Sam2Variant,
    digests: &mut CheckpointDigestCache,
) -> Result<SegmentationModelRevision, String> {
    let revision_id = digests.revision_id(path, "SAM2")?;
    let (suffix, display_name, family) = match variant {
        Sam2Variant::HieraTiny => ("tiny", "SAM 2.1 Hiera Tiny", "sam2.1-hiera"),
        Sam2Variant::HieraSmall => ("small", "SAM 2.1 Hiera Small", "sam2.1-hiera-small"),
        Sam2Variant::HieraBasePlus => {
            ("base-plus", "SAM 2.1 Hiera Base+", "sam2.1-hiera-base-plus")
        }
        Sam2Variant::HieraLarge => ("large", "SAM 2.1 Hiera Large", "sam2.1-hiera-large"),
    };
    Ok(SegmentationModelRevision {
        model_id: format!("sam2.1-hiera-{suffix}"),
        revision_id,
        display_name: display_name.into(),
        family: family.into(),
        runtime_id: "blockflow-sam2-rs-v1".into(),
        tasks: vec![
            SegmentationTaskKind::InteractiveBinaryInstance,
            SegmentationTaskKind::AutomaticInstance,
        ],
        prompts: vec![
            SegmentationPromptCapability::PositivePoints,
            SegmentationPromptCapability::NegativePoints,
            SegmentationPromptCapability::Boxes,
            SegmentationPromptCapability::DenseMask,
            SegmentationPromptCapability::PriorLogits,
        ],
        dimensionality: vec![
            SegmentationDimensionality::TwoD,
            SegmentationDimensionality::OrderedSequence,
        ],
        interactive_planes: vec![
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ],
        training_scopes: vec![ModelTrainingScope::MaskDecoder],
        label_schema: None,
        pretrained: true,
        archived: false,
        deployment_aliases: Vec::new(),
        evaluation: None,
    })
}

fn sam1_vit_b_revision(
    path: &Path,
    digests: &mut CheckpointDigestCache,
) -> Result<SegmentationModelRevision, String> {
    let revision_id = digests.revision_id(path, "SAM1")?;
    let file_name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (model_id, display_name) = if file_name.contains("em_organelles") {
        (
            "microsam-vit-b-em-organelles",
            "microSAM ViT-B EM Organelles",
        )
    } else if file_name.contains("_lm") {
        ("microsam-vit-b-lm", "microSAM ViT-B Light Microscopy")
    } else {
        ("sam1-vit-b", "SAM1 ViT-B")
    };
    Ok(SegmentationModelRevision {
        model_id: model_id.into(),
        revision_id,
        display_name: display_name.into(),
        family: "sam1-vit".into(),
        runtime_id: "blockflow-sam1-candle-v1".into(),
        tasks: vec![SegmentationTaskKind::InteractiveBinaryInstance],
        prompts: vec![
            SegmentationPromptCapability::PositivePoints,
            SegmentationPromptCapability::NegativePoints,
            SegmentationPromptCapability::Boxes,
            SegmentationPromptCapability::DenseMask,
            SegmentationPromptCapability::PriorLogits,
        ],
        dimensionality: vec![SegmentationDimensionality::TwoD],
        interactive_planes: vec![
            OrthogonalPlane::Xy,
            OrthogonalPlane::Xz,
            OrthogonalPlane::Yz,
        ],
        training_scopes: vec![ModelTrainingScope::MaskDecoder],
        label_schema: None,
        pretrained: true,
        archived: false,
        deployment_aliases: Vec::new(),
        evaluation: None,
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CachedCheckpointDigest {
    bytes: u64,
    modified_ns: u128,
    revision_id: String,
}

#[derive(Default, Deserialize, Serialize)]
struct CheckpointDigestCache {
    #[serde(skip)]
    file: Option<PathBuf>,
    entries: HashMap<String, CachedCheckpointDigest>,
}

impl CheckpointDigestCache {
    fn open(state_root: Option<&Path>) -> Self {
        let file = state_root.map(|root| root.join("model-digests.json"));
        let mut cache = file
            .as_ref()
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        cache.file = file;
        cache
    }

    fn revision_id(&mut self, path: &Path, kind: &str) -> Result<String, String> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|error| format!("resolve {kind} checkpoint {}: {error}", path.display()))?;
        let metadata = canonical
            .metadata()
            .map_err(|error| format!("stat {kind} checkpoint {}: {error}", path.display()))?;
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos());
        let key = canonical.to_string_lossy().into_owned();
        if let Some(cached) = self
            .entries
            .get(&key)
            .filter(|cached| cached.bytes == metadata.len() && cached.modified_ns == modified_ns)
        {
            return Ok(cached.revision_id.clone());
        }

        let mut file = std::fs::File::open(&canonical)
            .map_err(|error| format!("open {kind} checkpoint {}: {error}", path.display()))?;
        let mut digest = Sha256::new();
        let mut buffer = vec![0_u8; 1024 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| format!("hash {kind} checkpoint {}: {error}", path.display()))?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        let revision_id = format!("sha256:{:x}", digest.finalize());
        self.entries.insert(
            key,
            CachedCheckpointDigest {
                bytes: metadata.len(),
                modified_ns,
                revision_id: revision_id.clone(),
            },
        );
        if let Some(cache_file) = &self.file {
            if let Some(parent) = cache_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let temporary = cache_file.with_extension("json.tmp");
            let saved = serde_json::to_vec_pretty(self)
                .map_err(|error| error.to_string())
                .and_then(|bytes| {
                    std::fs::write(&temporary, bytes).map_err(|error| error.to_string())
                })
                .and_then(|()| {
                    std::fs::rename(&temporary, cache_file).map_err(|error| error.to_string())
                });
            if let Err(error) = saved {
                eprintln!("checkpoint digest cache {}: {error}", cache_file.display());
            }
        }
        Ok(revision_id)
    }
}

#[derive(Clone)]
struct AppState {
    /// One immutable catalog generation. Image roots, feature roots, browser entries and plates
    /// are never installed independently, so a request cannot observe a mixed publication.
    catalog: Arc<RwLock<Arc<LiveCatalogSnapshot>>>,
    catalog_scan: CatalogScanCoordinator,
    registry_config: RegistryConfig,
    /// One portable-renderer session per configured dataset, opened on first use. It is the
    /// same `LocalSession` the desktop runs, so a frame served here is the frame the desktop
    /// would display, rendered by the same route, and channel edits sent to it persist across
    /// requests from every client of that dataset.
    sessions: SessionStore,
    annotations: AnnotationStore,
    features: FeatureStore,
    jobs: JobStore,
    uploads: UploadStore,
    auth: AuthStore,
    /// Browser-safe immutable model revisions. Checkpoint paths remain private to the server.
    model_catalog: ModelCatalog,
    sam: Option<SamWorker>,
    sam_masks: SamMaskStore,
    annotation_snapshots: AnnotationSnapshotStore,
    movies: MovieStore,
    views: ViewStore,
    /// Palace tasks are not yet cancellable. The dispatcher retains one active task and only
    /// the newest waiting request, preventing an unbounded stale-render backlog.
    render_queue: mpsc::Sender<RenderDispatchCommand>,
    next_session_id: Arc<AtomicU64>,
}

#[derive(Clone, Default)]
struct RegistryConfig {
    explicit: Vec<String>,
    directories: Vec<PathBuf>,
    output_roots: Vec<JobOutputRoot>,
    sources: Vec<CatalogSourceConfig>,
    analysis_roots: Vec<PathBuf>,
    collections: CollectionCatalog,
    catalog_index: CatalogIndex,
    policy: LocalSourcePolicy,
    /// Last successful path registry. It makes hundreds of known images available immediately;
    /// the background walk remains authoritative and atomically replaces it.
    snapshot_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
struct LiveCatalogSnapshot {
    identity: CatalogIdentityIndex,
    datasets: HashMap<String, PathBuf>,
    overlays: HashMap<String, PathBuf>,
    /// Metadata/publication identity observed when this generation was installed. Controlled
    /// publications still bump the monotonic dataset version even when this digest is unchanged.
    fingerprints: HashMap<String, String>,
    entries: Vec<DatasetListEntry>,
    plates: PlateCatalog,
    revision: u64,
}

#[derive(Clone, Debug, Default)]
struct CatalogIdentityIndex {
    by_id: HashMap<DatasetId, (String, PathBuf, PathBuf)>,
    legacy_routes: HashMap<String, DatasetId>,
}

impl CatalogIdentityIndex {
    fn build(
        datasets: &HashMap<String, PathBuf>,
        overlays: &HashMap<String, PathBuf>,
    ) -> Result<Self, String> {
        let candidates = datasets
            .iter()
            .map(|(legacy_name, image_root)| {
                let feature_root = overlays
                    .get(legacy_name)
                    .cloned()
                    .unwrap_or_else(|| image_root.clone());
                // Catalog discovery can encounter the same physical store through two symlinked
                // source paths. Identity intentionally follows the filesystem object, so its
                // locators must be canonical too; otherwise harmless aliases look like an ID
                // collision and prevent the server from starting.
                let image_root = std::fs::canonicalize(image_root).map_err(|error| {
                    format!("resolve dataset locator {}: {error}", image_root.display())
                })?;
                let feature_root = std::fs::canonicalize(&feature_root).map_err(|error| {
                    format!(
                        "resolve feature locator {}: {error}",
                        feature_root.display()
                    )
                })?;
                // Features may be redirected to a writable overlay, but adding/removing that
                // locator must never change the identity of the image it annotates.
                let (base_id, physical_key) =
                    dataset_identity::stable_dataset_identity(&image_root)?;
                Ok::<_, String>((
                    base_id,
                    physical_key,
                    image_root.clone(),
                    legacy_name.clone(),
                    image_root,
                    feature_root,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let resolved_ids = dataset_identity::disambiguate_collisions(candidates.iter().map(
            |(base_id, physical_key, identity_root, _, _, _)| {
                (base_id.clone(), physical_key.clone(), identity_root.clone())
            },
        ))
        .into_iter()
        .map(|(id, path)| (path, id))
        .collect::<HashMap<_, _>>();
        let mut candidates = candidates
            .into_iter()
            .map(
                |(_, _, identity_root, legacy_name, image_root, feature_root)| {
                    (
                        resolved_ids[&identity_root].clone(),
                        legacy_name,
                        image_root,
                        feature_root,
                    )
                },
            )
            .collect::<Vec<_>>();
        candidates.sort_by(|left, right| left.1.cmp(&right.1));
        let mut index = Self::default();
        for (id, legacy_name, image_root, feature_root) in candidates {
            // Equal resolved IDs mean equal physical keys: genuine hash collisions were already
            // disambiguated above. Some filesystems expose one object through multiple canonical
            // mount paths, so locator text is not a valid reason to reject the alias. Keep the
            // lexicographically first route as the opaque-ID locator and map every presentation
            // route to that same stable record.
            if !index.by_id.contains_key(&id) {
                index
                    .by_id
                    .insert(id.clone(), (legacy_name.clone(), image_root, feature_root));
            }
            index.legacy_routes.insert(legacy_name, id);
        }
        Ok(index)
    }
}

#[derive(Clone, Debug)]
struct CatalogSourceConfig {
    id: String,
    display_name: String,
    root: Option<PathBuf>,
    writable: bool,
}

#[derive(Clone, Default)]
struct CatalogScanCoordinator {
    status: Arc<RwLock<CatalogScanStatus>>,
    /// Serializes filesystem publication. Readers keep using the preceding immutable maps while
    /// a worker holds this gate.
    gate: Arc<Mutex<()>>,
}

impl CatalogScanCoordinator {
    fn status(&self) -> CatalogScanStatus {
        self.status
            .read()
            .map(|status| status.clone())
            .unwrap_or_default()
    }

    fn initialize(&self, revision: u64, datasets: usize) {
        if let Ok(mut status) = self.status.write() {
            status.catalog_revision = revision;
            status.datasets = datasets;
            status.phase = "idle".into();
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedCatalogSnapshot {
    /// Durable canonical identity records. The path maps below remain a backward-compatible
    /// locator representation for snapshots written before stable IDs existed.
    #[serde(default)]
    identity_records: Vec<PersistedDatasetIdentity>,
    datasets: BTreeMap<String, String>,
    #[serde(default)]
    overlays: BTreeMap<String, String>,
    #[serde(default)]
    entries: Vec<DatasetListEntry>,
    #[serde(default)]
    plates: PlateCatalog,
    #[serde(default)]
    collection_manifests: Vec<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedDatasetIdentity {
    id: DatasetId,
    legacy_name: String,
    image_path: String,
    feature_path: String,
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

impl AppState {
    fn catalog_snapshot(&self) -> Result<Arc<LiveCatalogSnapshot>, ApiError> {
        self.catalog
            .read()
            .map(|snapshot| snapshot.clone())
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "catalog snapshot lock failed".into(),
                )
            })
    }

    fn install_catalog(&self, mut snapshot: LiveCatalogSnapshot) -> Result<(), ApiError> {
        snapshot.identity = CatalogIdentityIndex::build(&snapshot.datasets, &snapshot.overlays)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        *self.catalog.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog snapshot lock failed".into(),
            )
        })? = Arc::new(snapshot);
        Ok(())
    }

    fn resolve_dataset_record(
        &self,
        locator: impl AsRef<str>,
    ) -> Result<(DatasetId, String, PathBuf), ApiError> {
        let locator = locator.as_ref();
        let snapshot = self.catalog_snapshot()?;
        let id = snapshot
            .identity
            .legacy_routes
            .get(locator)
            .cloned()
            .unwrap_or_else(|| DatasetId(locator.to_owned()));
        if let Some((legacy_name, image_root, _)) = snapshot.identity.by_id.get(&id) {
            return Ok((id, legacy_name.clone(), image_root.clone()));
        }
        Err((
            StatusCode::NOT_FOUND,
            "unknown configured dataset identity or legacy name".into(),
        ))
    }

    fn resolve_dataset(&self, name: impl AsRef<str>) -> Result<PathBuf, ApiError> {
        self.resolve_dataset_record(name).map(|(_, _, root)| root)
    }

    /// The root a dataset's labels, tables and review state live under: an overlay dataset's
    /// own root, otherwise the image root.
    fn resolve_features(&self, name: impl AsRef<str>) -> Result<PathBuf, ApiError> {
        let snapshot = self.catalog_snapshot()?;
        let (id, _, _) = self.resolve_dataset_record(name)?;
        snapshot
            .identity
            .by_id
            .get(&id)
            .map(|(_, _, feature_root)| feature_root.clone())
            .ok_or((StatusCode::NOT_FOUND, "unknown dataset identity".into()))
    }

    fn dataset_list(&self) -> Result<DatasetList, ApiError> {
        let snapshot = self.catalog_snapshot()?;
        let mut entries = snapshot.entries.clone();
        let entry_by_name = entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.clone()))
            .collect::<HashMap<_, _>>();
        let mut records = BTreeMap::<DatasetId, DatasetRecord>::new();
        for entry in &mut entries {
            let Some(id) = snapshot.identity.legacy_routes.get(&entry.name).cloned() else {
                continue;
            };
            entry.dataset_id = id.clone();
            let feature_entry = entry
                .overlays
                .iter()
                .find_map(|name| entry_by_name.get(name))
                .unwrap_or(entry);
            let version = self
                .sessions
                .dataset_versions
                .version(id.as_str())
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
                .try_into()
                .map_err(|message: &'static str| {
                    (StatusCode::INTERNAL_SERVER_ERROR, message.to_owned())
                })?;
            let record = records.entry(id.clone()).or_insert_with(|| DatasetRecord {
                id: id.clone(),
                source_id: entry.source_id.clone(),
                logical_path: entry.path.clone(),
                image_locator: DatasetLocator {
                    source_id: entry.source_id.clone(),
                    logical_path: entry.path.clone(),
                },
                feature_locator: DatasetLocator {
                    source_id: feature_entry.source_id.clone(),
                    logical_path: feature_entry.path.clone(),
                },
                kind: if entry.overlay_of.is_some() {
                    DatasetKind::Overlay
                } else {
                    DatasetKind::Image
                },
                publication_version: version,
                fingerprint: snapshot
                    .fingerprints
                    .get(&entry.name)
                    .cloned()
                    .unwrap_or_default(),
                legacy_names: Vec::new(),
            });
            if !record.legacy_names.contains(&entry.name) {
                record.legacy_names.push(entry.name.clone());
                record.legacy_names.sort();
            }
        }
        let plates = snapshot
            .plates
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect();
        Ok(DatasetList {
            records: records.into_values().collect(),
            legacy_datasets: Vec::new(),
            sources: self
                .registry_config
                .sources
                .iter()
                .map(|source| CatalogSource {
                    id: source.id.clone(),
                    display_name: source.display_name.clone(),
                    kind: CatalogSourceKind::Local,
                    capabilities: CatalogSourceCapabilities {
                        refresh: true,
                        write_metadata: source.writable,
                        organize: source.writable && source.root.is_some(),
                    },
                    error: None,
                })
                .collect(),
            metadata_keys: metadata_key_summaries(&entries),
            entries,
            plates,
            catalog_revision: snapshot.revision,
            scan: self.catalog_scan.status(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct SessionId(u64);

/// Portable-renderer sessions keyed by configured dataset name.
struct SessionStore {
    view_scope: Option<String>,
    sessions: Arc<Mutex<HashMap<String, LocalSession>>>,
    session_lru: Arc<Mutex<VecDeque<String>>>,
    revisions: Arc<Mutex<HashMap<String, String>>>,
    dataset_versions: DatasetVersionStore,
    pixels: DatasetPixels,
    portable_renderer: PortableRendererContext,
    physical_objects: physical_object_store::PhysicalObjectStore,
}

// A tab gets its own mutable recipe. Native readers/chunk caches remain shared.
tokio::task_local! { static REQUEST_VIEW_SCOPE: Option<String>; }
fn current_view_scope() -> Option<String> {
    REQUEST_VIEW_SCOPE.try_with(Clone::clone).ok().flatten()
}
impl Clone for SessionStore {
    fn clone(&self) -> Self {
        Self {
            view_scope: self.view_scope.clone().or_else(current_view_scope),
            sessions: self.sessions.clone(),
            session_lru: self.session_lru.clone(),
            revisions: self.revisions.clone(),
            dataset_versions: self.dataset_versions.clone(),
            pixels: self.pixels.clone(),
            portable_renderer: self.portable_renderer.clone(),
            physical_objects: self.physical_objects.clone(),
        }
    }
}
impl SessionStore {
    const MAX_RECIPES: usize = 256;

    fn session_key(&self, dataset: &str) -> String {
        match self.view_scope.clone().or_else(current_view_scope) {
            Some(scope) => format!("{scope}\0{dataset}"),
            None => dataset.to_owned(),
        }
    }

    fn stable_session_key(&self, root: &Path) -> Result<String, String> {
        let dataset = dataset_identity::stable_dataset_id(root)?;
        Ok(self.session_key(dataset.as_str()))
    }

    fn touch_session(&self, key: &str) {
        if let Ok(mut lru) = self.session_lru.lock() {
            lru.retain(|candidate| candidate != key);
            lru.push_back(key.to_owned());
        }
    }

    fn admit_session(&self, sessions: &mut HashMap<String, LocalSession>, key: &str) {
        while sessions.len() >= Self::MAX_RECIPES {
            let oldest = self
                .session_lru
                .lock()
                .ok()
                .and_then(|mut lru| {
                    while let Some(candidate) = lru.pop_front() {
                        if sessions.contains_key(&candidate) {
                            return Some(candidate);
                        }
                    }
                    None
                })
                .or_else(|| sessions.keys().next().cloned());
            let Some(oldest) = oldest else { break };
            // The request keeps its cloned snapshot and decoded pixels live. Evicting here only
            // discards mutable display recipe state for the least recently used inactive view.
            sessions.remove(&oldest);
        }
        self.touch_session(key);
    }
}

fn published_scientific_session(dataset: &str, root: &Path) -> Result<LocalSession, String> {
    SCIENTIFIC_SESSION_STORE
        .get_or_init(SessionStore::default)
        .session_for(dataset, root)
}

pub(crate) fn published_scientific_revision(dataset: &str, root: &Path) -> Result<String, String> {
    SCIENTIFIC_SESSION_STORE
        .get_or_init(SessionStore::default)
        .revision_for(dataset, root)
}

pub(crate) fn published_scientific_source_identity(
    dataset: &str,
    root: &Path,
) -> Result<(String, newvolim_protocol::PinnedDatasetVersion, String), String> {
    let store = SCIENTIFIC_SESSION_STORE.get_or_init(SessionStore::default);
    let stable = dataset_identity::stable_dataset_id(root)?.0;
    let publication = store
        .dataset_versions
        .version(&stable)?
        .try_into()
        .map_err(|message: &'static str| message.to_owned())?;
    let revision = store.revision_for(dataset, root)?;
    Ok((stable, publication, revision))
}
fn scoped_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let scope = current_view_scope();
    tokio::task::spawn_blocking(move || REQUEST_VIEW_SCOPE.sync_scope(scope, work))
}
async fn isolate_view_recipe(request: Request<Body>, next: middleware::Next) -> Response {
    let query_scope = request.uri().query().and_then(|query| {
        serde_urlencoded::from_str::<HashMap<String, String>>(query)
            .ok()
            .and_then(|mut fields| fields.remove("viewScope"))
    });
    let scope = request
        .headers()
        .get("x-rozt-view")
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .or(query_scope);
    if scope.as_ref().is_some_and(|s| {
        s.is_empty()
            || s.len() > 96
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }) {
        return (StatusCode::BAD_REQUEST, "invalid view scope").into_response();
    }
    REQUEST_VIEW_SCOPE.scope(scope, next.run(request)).await
}

impl Default for SessionStore {
    fn default() -> Self {
        Self {
            view_scope: None,
            sessions: Default::default(),
            session_lru: Default::default(),
            revisions: Default::default(),
            dataset_versions: Default::default(),
            pixels: Default::default(),
            portable_renderer: Default::default(),
            physical_objects: Default::default(),
        }
    }
}

impl SessionStore {
    fn with_pixels(pixels: DatasetPixels) -> Self {
        Self {
            view_scope: None,
            sessions: Default::default(),
            session_lru: Default::default(),
            revisions: Default::default(),
            dataset_versions: Default::default(),
            pixels,
            portable_renderer: Default::default(),
            physical_objects: Default::default(),
        }
    }

    fn with_physical_state(mut self, root: Option<PathBuf>) -> Self {
        self.physical_objects = physical_object_store::PhysicalObjectStore::with_root(root);
        self
    }

    fn with_dataset_versions(mut self, versions: DatasetVersionStore) -> Self {
        self.dataset_versions = versions;
        self
    }

    fn prewarm_portable_renderer(&self) -> bool {
        self.portable_renderer.prewarm()
    }

    fn attach_physical_objects(
        &self,
        root: &Path,
        mut session: LocalSession,
    ) -> Result<LocalSession, String> {
        // Unitless images remain viewable; they cannot import physical surfaces.
        if physical_object_store::PhysicalObjectStore::supports_units(&session) {
            let objects = self.physical_objects.list(root, &session)?;
            session
                .set_registered_surfaces(objects.annotations)
                .map_err(|e| e.to_string())?;
        }
        Ok(session)
    }

    /// A snapshot of the dataset's session, opening it on first use: the dataset is opened and
    /// its default image layer prepared exactly as the desktop's open command does. The
    /// snapshot is a clone; it shares the store's WGPU device and carries the channel state as
    /// of now, so a render never holds the store's lock.
    fn session_for(&self, dataset: &str, root: &Path) -> Result<LocalSession, String> {
        let stable_dataset = dataset_identity::stable_dataset_id(root)?.0;
        let source_revision = self.revision_for(dataset, root)?;
        let publication = self
            .dataset_versions
            .version(&stable_dataset)?
            .try_into()
            .map_err(|message: &'static str| message.to_owned())?;
        let key = self.session_key(&stable_dataset);
        let requested_root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let existing = {
            let sessions = self
                .sessions
                .lock()
                .map_err(|_| "portable session store lock was poisoned".to_owned())?;
            sessions.get(&key).cloned()
        };
        if let Some(session) = existing {
            let primary_matches = session
                .source_identity(newvolim_scene::LayerId(0), session.timepoint())
                .is_ok_and(|source| {
                    source.dataset_id.0 == stable_dataset
                        && source.publication == publication
                        && source.source_revision == source_revision
                });
            let root_matches = session
                .dataset_root()
                .map(|cached| cached.canonicalize().unwrap_or(cached) == requested_root)
                .unwrap_or(false);
            if primary_matches && root_matches {
                self.touch_session(&key);
                return self.attach_physical_objects(root, session);
            }
            if let Ok(mut sessions) = self.sessions.lock() {
                sessions.remove(&key);
            }
            if let Ok(mut lru) = self.session_lru.lock() {
                lru.retain(|candidate| candidate != &key);
            }
        }
        // Metadata opening, sampled default windows and source preparation can touch disk. Build
        // outside the registry lock so one user's new tab does not pause every established tab.
        // A same-key race is resolved below in favour of the session inserted first, preserving
        // any display edits it received while this candidate was being prepared.
        let mut session = LocalSession::with_dataset_pixels_and_renderer(
            self.pixels.clone(),
            self.portable_renderer.clone(),
        );
        session
            .open_local_omezarr(root)
            .map_err(|error| error.to_string())?;
        session
            .prepare_default_portable_image_layer()
            .map_err(|error| error.to_string())?;
        session
            .bind_image_layer_source_identity(
                newvolim_scene::LayerId(0),
                stable_dataset.clone(),
                publication,
                source_revision,
            )
            .map_err(|error| error.to_string())?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = if let Some(existing) = sessions.get(&key) {
            existing.clone()
        } else {
            self.admit_session(&mut sessions, &key);
            sessions.insert(key, session.clone());
            session
        };
        drop(sessions);
        self.touch_session(&self.session_key(&stable_dataset));
        self.attach_physical_objects(root, session)
    }

    /// Stable identity for immutable image tile URLs. Metadata is hashed only once per opened
    /// dataset; explicit dataset eviction invalidates both the session and this revision.
    fn revision_for(&self, _dataset: &str, root: &Path) -> Result<String, String> {
        let stable_dataset = dataset_identity::stable_dataset_id(root)?.0;
        {
            let revisions = self
                .revisions
                .lock()
                .map_err(|_| "dataset revision cache lock was poisoned".to_owned())?;
            // Content identity belongs to the immutable dataset, not to a tab's mutable view
            // recipe. Using `session_key` here meant a scoped request looked up
            // `scope\0dataset` but inserted `dataset`: every frame in the ordinary UI missed this
            // cache and re-hashed metadata.
            if let Some(revision) = revisions.get(&stable_dataset) {
                return Ok(revision.clone());
            }
        }
        // Hashing may touch several metadata files. Do not serialize unrelated dataset opens on
        // the map lock; a same-dataset race may compute twice, then converges on one value below.
        let metadata_revision = zarr_metadata_revision(root)?;
        let dataset_version = self.dataset_versions.version(&stable_dataset)?;
        let revision = format!("dataset-v{dataset_version};{metadata_revision}");
        let mut revisions = self
            .revisions
            .lock()
            .map_err(|_| "dataset revision cache lock was poisoned".to_owned())?;
        Ok(revisions.entry(stable_dataset).or_insert(revision).clone())
    }

    /// Forget every cached session that reads `root` (as its dataset or as an added layer) or is
    /// keyed by `dataset`, so the next request reopens the store and sees changed metadata — a
    /// pyramid level added in place. Channel edits held by those sessions are dropped with them.
    fn evict_dataset(&self, dataset: &str, root: &Path) -> Result<(usize, DatasetVersion), String> {
        // Publication can atomically replace the root. In that case its inode is already new, so
        // the typed canonical ID supplied by the job hook is the only correct eviction key.
        let stable_dataset = if dataset.starts_with("ds_") {
            dataset.to_owned()
        } else {
            dataset_identity::stable_dataset_id(root)?.0
        };
        let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let before = sessions.len();
        sessions.retain(|name, session| {
            name.rsplit_once('\0')
                .map_or(name.as_str(), |(_, suffix)| suffix)
                != stable_dataset
                && !session
                    .dataset_roots()
                    .iter()
                    .any(|reads| reads.starts_with(&root) || root.starts_with(reads))
        });
        let removed = before - sessions.len();
        if let Ok(mut lru) = self.session_lru.lock() {
            lru.retain(|key| sessions.contains_key(key));
        }
        drop(sessions);
        if let Ok(mut revisions) = self.revisions.lock() {
            revisions.remove(&stable_dataset);
        }
        let version = self.dataset_versions.bump(&stable_dataset)?;
        Ok((removed, version))
    }

    /// Add a configured dataset as a further image layer of another dataset's session. Only
    /// registry names are accepted, never paths: the registry stays the single authority.
    fn add_layer(
        &self,
        dataset: &str,
        root: &Path,
        _layer_dataset: &str,
        layer_root: &Path,
        source_revision: &str,
        instance_id: &str,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while adding a layer".to_owned())?;
        let stable_layer = dataset_identity::stable_dataset_id(layer_root)?.0;
        let publication = self
            .dataset_versions
            .version(&stable_layer)?
            .try_into()
            .map_err(|message: &'static str| message.to_owned())?;
        session
            .add_portable_image_layer_instance_with_publication(
                layer_root,
                stable_layer,
                publication,
                source_revision.to_owned(),
                instance_id.to_owned(),
            )
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    fn remove_layer(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while removing a layer".to_owned())?;
        session
            .remove_image_layer(newvolim_scene::LayerId(layer_id))
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    fn move_layer(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        direction: i8,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while moving a layer".to_owned())?;
        session
            .move_image_layer(newvolim_scene::LayerId(layer_id), direction)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    fn set_layer_translation(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        translation: [f64; 3],
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while placing a layer".to_owned())?;
        session
            .set_image_layer_translation(newvolim_scene::LayerId(layer_id), translation)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    fn set_layer_placement(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        edit: newvolim_protocol::ImageInstancePlacementEdit,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned")?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or("portable session vanished while placing an image")?;
        let layers = session.layer_channels();
        let target = layers
            .iter()
            .find(|l| l.layer_id == layer_id)
            .ok_or("image instance is absent")?;
        if target.source_revision != edit.source_revision {
            return Err("image source revision changed; refresh before placing it".into());
        }
        let pose = validated_image_placement(session, layer_id, &edit)?;
        session
            .set_image_layer_placement(newvolim_scene::LayerId(layer_id), pose)
            .map_err(|e| e.to_string())?;
        Ok(session.layer_channels())
    }

    fn set_image_display_state(
        &self,
        dataset: &str,
        root: &Path,
        state: ImageInstanceDisplayStateRequest,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while applying display state".to_owned())?;
        session
            .apply_image_display_states(&state.instances)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    /// Show or hide one image layer of a dataset's portable session.
    fn set_layer_visible(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        visible: bool,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while editing".to_owned())?;
        session
            .set_layer_visible(newvolim_scene::LayerId(layer_id), visible)
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }

    /// Atomically replace scene-wide settings after validating them on a session clone.
    fn set_settings(
        &self,
        dataset: &str,
        root: &Path,
        settings: SceneSettings,
    ) -> Result<SceneSettings, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "session vanished while setting the depth scale".to_owned())?;
        let mut next = session.clone();
        next.set_depth_scale(settings.depth_scale)
            .map_err(|error| error.to_string())?;
        next.set_timepoint(settings.timepoint)
            .map_err(|error| error.to_string())?;
        next.set_time_selection_policy(settings.time_selection_policy)
            .map_err(|error| error.to_string())?;
        *session = next;
        Ok(scene_settings(session))
    }

    fn set_channel_state(
        &self,
        dataset: &str,
        root: &Path,
        layer_id: u64,
        channel: usize,
        state: ChannelStateInput,
    ) -> Result<Vec<LayerChannelSummary>, String> {
        self.session_for(dataset, root)?;
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "portable session store lock was poisoned".to_owned())?;
        let session = sessions
            .get_mut(&self.stable_session_key(root)?)
            .ok_or_else(|| "portable session vanished while editing".to_owned())?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel,
                state.into_state()?,
            )
            .map_err(|error| error.to_string())?;
        Ok(session.layer_channels())
    }
}

struct FrameJob {
    admitted_at: Instant,
    /// Monotonic camera generation assigned by the client before concurrent scene preparation.
    /// Dispatcher ordering must use this value, never task/channel arrival order.
    request_generation: u64,
    session_prepare_ms: f64,
    captured_session: Option<LocalSession>,
    /// Socket scene state is prepared once per immutable scene revision. Camera-only requests
    /// share this cell, so annotation binding, marker extraction and instance placement never
    /// run in the high-frequency camera path.
    prepared_scene: Option<Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>>,
    session_id: SessionId,
    sessions: SessionStore,
    annotations: AnnotationStore,
    annotation_roots: HashMap<String, PathBuf>,
    features: FeatureStore,
    object_overlays: Vec<ObjectOverlayRequest>,
    selected_label_overlays: Vec<SelectedLabel3dRequest>,
    instance_overlays: Vec<newvolim_protocol::ImageInstanceOverlays>,
    movie_scene: Option<newvolim_protocol::SceneSnapshot>,
    root: PathBuf,
    /// Where the overlays' tables live: `root`, or an overlay dataset's own root.
    feature_root: PathBuf,
    size: FrameSize,
    controls: CameraControls,
    render_work: VolumeRenderWork,
    wants_depth: bool,
    lossy_interactive: bool,
    view: RenderView,
    crosshair: Option<[u32; 3]>,
    slice_zooms: [f64; 3],
    response: oneshot::Sender<RenderResult>,
}

enum RenderDispatchCommand {
    Render(FrameJob),
    Close(SessionId),
}

#[derive(Clone)]
pub(crate) struct PreparedScientificScene {
    pub(crate) session: Option<LocalSession>,
    pub(crate) markers: Arc<MarkerSet>,
}

#[derive(Clone)]
struct InstalledVolumeScene {
    scene: newvolim_protocol::VolumeScene,
    prepared: Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VolumeRenderWork {
    Present(VolumeRenderIntent),
    Refine,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VolumeImageCodec {
    Png,
    LosslessWebp,
    LossyWebp,
}

impl VolumeImageCodec {
    const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::LosslessWebp | Self::LossyWebp => "image/webp",
        }
    }

    const fn wire_codec(self) -> FrameCodec {
        match self {
            Self::Png => FrameCodec::Png,
            Self::LosslessWebp => FrameCodec::LosslessWebp,
            Self::LossyWebp => FrameCodec::LossyWebp,
        }
    }
}

struct RenderedFrame {
    png: Vec<u8>,
    mime_type: &'static str,
    codec: FrameCodec,
    ray_distance_pfm: Option<Vec<u8>>,
    render_ms: f64,
    /// Detection markers drawn and the objects their overlays matched (before decimation).
    objects_shown: u64,
    objects_total: u64,
    /// Which route produced the frame, for the `Server-Timing` header and the socket reply.
    renderer: &'static str,
    /// Palace may return a usable preview while its residency loop is still refining.
    progress: &'static str,
    prepare_ms: f64,
    annotation_projection_ms: f64,
    native_timings: Option<palace_frame::PersistentRenderTimings>,
    portable_gpu_ms: f64,
    attachment_ms: f64,
    overlay_ms: f64,
    encode_ms: f64,
    queue_ms: f64,
    session_prepare_ms: f64,
    cache: RenderCacheTelemetry,
    portable_phases: PortablePhaseTelemetry,
}

#[derive(Clone, Copy, Debug, Default)]
struct RenderCacheTelemetry {
    chunk_hits: u64,
    chunk_misses: u64,
    page_hits: u64,
    page_misses: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct PortablePhaseTelemetry {
    pack_ms: f64,
    prepare_ms: f64,
    submit_wait_ms: f64,
    decode_ms: f64,
    passes: u64,
}

struct VolumeRenderFrame {
    png: Vec<u8>,
    mime_type: &'static str,
    codec: VolumeImageCodec,
    ray_distance_pfm: Option<Vec<u8>>,
    renderer: &'static str,
    native_timings: Option<palace_frame::PersistentRenderTimings>,
    portable_gpu_ms: f64,
    attachment_ms: f64,
    overlay_ms: f64,
    encode_ms: f64,
    annotation_projection_ms: f64,
    cache: RenderCacheTelemetry,
    portable_phases: PortablePhaseTelemetry,
}

// Keep moving-camera work below one 60 Hz browser interval. At 10 ms Palace's render/resolve,
// scene preparation and WebP encoding together took about 19--23 ms: slow pointer movement was
// smooth, but input arriving every animation frame crossed the service-rate boundary and made
// the newest-only queue skip sharply. The settled request restores full convergence immediately
// after input stops, so spending fewer samples on a transient frame is the correct trade-off.
const PALACE_INTERACTIVE_BUDGET: Duration = Duration::from_millis(5);
// Settled work begins only after the camera debounce. A full convergence-sized slice avoids
// repeatedly rebuilding and submitting the same persistent Palace frame across refinements.
const PALACE_SETTLED_BUDGET: Duration = Duration::from_millis(50);
/// Palace's deadline bounds a convergence slice, not an individual Vulkan dispatch. Very short
/// slices repeat setup and can turn a two-pass refinement into many long, non-preemptible passes.
/// Responsiveness instead comes from the idle delay, low-priority admission, and latest-only
/// pending camera state; once refinement is admitted, give it enough time to converge efficiently.
const PALACE_REFINEMENT_BUDGET: Duration = Duration::from_millis(50);
/// Do not start background convergence immediately after the useful settled preview. This timer
/// is owned by the socket request and is aborted when a newer camera arrives.
const PALACE_REFINEMENT_IDLE: Duration = Duration::from_millis(120);
fn encode_portable_volume_transport(
    attachments: &palace_core::gpu::PortableFrameAttachments,
    wants_depth: bool,
    codec: VolumeImageCodec,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let image = match codec {
        VolumeImageCodec::Png => {
            palace_png::encode_portable_for_transport(attachments, false)
                .into_parts()
                .0
        }
        VolumeImageCodec::LosslessWebp => palace_png::encode_rgba_webp_parts(
            attachments.width,
            attachments.height,
            &attachments.rgba,
        )?,
        VolumeImageCodec::LossyWebp => palace_png::encode_rgba_webp_lossy_parts(
            attachments.width,
            attachments.height,
            &attachments.rgba,
            78.0,
        )?,
    };
    let depth = if wants_depth {
        let depth = palace_png::RayDistanceFrame::new(
            attachments.width,
            attachments.height,
            attachments.first_opacity_distance.clone(),
        )
        .map_err(|error| error.to_string())?;
        Some(palace_png::encode_ray_distance_pfm(&depth))
    } else {
        None
    };
    Ok((image, depth))
}

fn encode_palace_volume_transport(
    attachments: &palace_png::FrameAttachments,
    wants_depth: bool,
    codec: VolumeImageCodec,
) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let image = match codec {
        VolumeImageCodec::Png => palace_png::encode_rgba(attachments.color()),
        VolumeImageCodec::LosslessWebp => palace_png::encode_rgba_webp(attachments.color())?,
        VolumeImageCodec::LossyWebp => palace_png::encode_rgba_webp_lossy_parts(
            attachments.color().width(),
            attachments.color().height(),
            attachments.color().pixels(),
            78.0,
        )?,
    };
    let depth = wants_depth
        .then(|| {
            attachments
                .ray_distance()
                .map(palace_png::encode_ray_distance_pfm)
        })
        .flatten();
    Ok((image, depth))
}

fn palace_native_scalar_request(
    session: &LocalSession,
) -> Option<(PathBuf, Vec<(ScalarVolumeSource, ScalarTransfer)>)> {
    let native = session.palace_native_scalar_channels()?;
    let root = native.first()?.root.clone();
    let channels = native
        .into_iter()
        .map(|native| {
            let rotation = native.placement.rotation_matrix();
            let placement = ScalarPlacement::new(std::array::from_fn(|palace_row| {
                let xyz_row = 2 - palace_row;
                std::array::from_fn(|column| {
                    if column < 3 {
                        rotation[xyz_row][2 - column] as f32
                    } else {
                        native.placement.translation_xyz[xyz_row] as f32
                    }
                })
            }))
            .ok()?;
            Some((
                ScalarVolumeSource {
                    root: native.root,
                    selection: ScalarVolumeSelection {
                        source_revision: native.source_revision,
                        source_index: native.source_index,
                        timepoint: native.timepoint,
                        channel_axis: native.channel_axis,
                        time_axis: native.time_axis,
                        spatial_axes_xyz: native.spatial_axes_xyz,
                    },
                },
                ScalarTransfer {
                    window: [
                        native.channel.window.start as f32,
                        native.channel.window.end as f32,
                    ],
                    color_srgb: native.channel.color_srgb,
                    opacity: native.channel.opacity,
                    inverted: native.channel.inverted,
                    opacity_reference_scale: native.opacity_reference_scale,
                    placement,
                    render_mode: match native.channel.volume_mode {
                        newvolim_scene::ChannelVolumeMode::Volume => ScalarRenderMode::Volume,
                        newvolim_scene::ChannelVolumeMode::Isosurface => {
                            ScalarRenderMode::Isosurface {
                                value: native.channel.isosurface_value,
                            }
                        }
                    },
                },
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((root, channels))
}

fn palace_native_masks(markers: &MarkerSet) -> Option<Vec<NativeMaskVolume>> {
    markers
        .masks
        .iter()
        .map(|mask| {
            if mask.cache_id == 0
                || mask.palette_indices.is_empty()
                || mask
                    .voxel_size_xyz
                    .iter()
                    .any(|value| !value.is_finite() || *value <= 0.0)
            {
                return None;
            }
            let rotation = mask.placement.rotation_matrix();
            // inverse rotation is the transpose. Input columns are scene Z,Y,X while output rows
            // are native voxel X,Y,Z, hence the explicit axis reversal.
            let scene_zyx_to_voxel_xyz = std::array::from_fn(|native_axis| {
                let inverse_row = std::array::from_fn::<_, 3, _>(|scene_xyz_axis| {
                    rotation[scene_xyz_axis][native_axis]
                });
                std::array::from_fn(|column| {
                    if column < 3 {
                        (inverse_row[2 - column] / f64::from(mask.voxel_size_xyz[native_axis]))
                            as f32
                    } else {
                        (-inverse_row
                            .iter()
                            .zip(mask.placement.translation_xyz)
                            .map(|(coefficient, translation)| coefficient * translation)
                            .sum::<f64>()
                            / f64::from(mask.voxel_size_xyz[native_axis]))
                            as f32
                    }
                })
            });
            let pack = |rgba: [u8; 4]| u32::from_le_bytes(rgba);
            Some(NativeMaskVolume {
                cache_id: mask.cache_id,
                dimensions_xyz: mask.dimensions_xyz,
                occupied_min_xyz: mask.occupied_min_xyz,
                occupied_max_xyz: mask.occupied_max_xyz,
                scene_zyx_to_voxel_xyz,
                palette_indices: mask.palette_indices.clone(),
                palette_rgba: mask
                    .palette
                    .iter()
                    .copied()
                    .map(pack)
                    .collect::<Vec<_>>()
                    .into(),
                default_rgba: pack(mask.rgba),
                shaded: mask.shaded,
                surface_only: mask.surface_only,
                exclude_volume_boundary: mask.exclude_volume_boundary,
            })
        })
        .collect()
}

fn palace_native_markers(
    markers: &MarkerSet,
    camera: &newvolim_residency::points::ProjectionCamera,
    size: FrameSize,
) -> Option<Vec<NativeProjectedMarker>> {
    if !markers.segments.is_empty() || markers.points.len() > 1_000_000 {
        return None;
    }
    Some(
        markers
            .points
            .iter()
            .filter_map(|point| {
                let projection = camera.project(point.position_zyx, size.width, size.height)?;
                let scale = camera.pixels_per_unit(projection.forward_distance, size.height);
                let radius = (point.radius_world.max(0.0) * scale)
                    .max(point.radius_pixels)
                    .clamp(
                        newvolim_residency::points::MIN_MARKER_RADIUS_PIXELS,
                        newvolim_residency::points::MAX_MARKER_RADIUS_PIXELS,
                    );
                (radius.is_finite() && scale.is_finite() && scale > 0.0).then_some(
                    NativeProjectedMarker {
                        center_pixel: projection.pixel,
                        center_distance: projection.ray_distance,
                        depth_radius: radius / scale,
                        radius_pixels: radius,
                        rgba: point.rgba,
                    },
                )
            })
            .collect(),
    )
}

/// The volume frame for one request. With the dataset's portable session available this is
/// `scene_route_frame` — the same function the desktop displays and picks against, in its own
/// order of preference (demand-driven, static Palace scene, native recorder) — with the
/// session's annotations composited over a Palace frame. Without a session (a dataset that
/// cannot be opened as a portable layer, or a route error) it is Palace's Vulkan raycaster,
/// which is what every server frame was before.
fn render_volume_frame(
    session: Option<&LocalSession>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
    markers: &MarkerSet,
    palace_native: Option<&PalaceNativeService>,
    render_intent: VolumeRenderIntent,
    wants_depth: bool,
    image_codec: VolumeImageCodec,
    stage: &mut RenderStageRelease,
) -> Result<VolumeRenderFrame, String> {
    if let Some(session) = session {
        let layer_summaries = session.layer_channels();
        let visible_layers = layer_summaries
            .iter()
            .filter(|layer| layer.visible && layer.channels.iter().any(|channel| channel.enabled))
            .collect::<Vec<_>>();
        let semantics = RenderSemantics {
            visible_image_layers: visible_layers.len(),
            enabled_channels: visible_layers
                .iter()
                .map(|layer| {
                    layer
                        .channels
                        .iter()
                        .filter(|channel| channel.enabled)
                        .count()
                })
                .sum(),
            transformed_layers: visible_layers
                .iter()
                .any(|layer| layer.transform != layer.source_transform),
            projected_annotations: session.has_projected_annotation_fallback(),
            world_annotations: session.world_graph_annotations().is_some(),
            marker_points: !markers.points.is_empty(),
            marker_segments: !markers.segments.is_empty(),
            mask_volumes: !markers.masks.is_empty(),
            wants_depth,
        };
        let request = NativePortableDrawRequest {
            orientation: controls.orientation,
            focus_xyz: controls.focus_xyz,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: size.width,
            height: size.height,
            orbit_x: controls.orbit_delta[0],
            orbit_y: controls.orbit_delta[1],
            zoom: controls.zoom,
        };
        // Every image layer hidden: overlays over an empty frame of the same camera geometry.
        if !session.has_visible_image_layer() {
            let _empty_plan = admit_render_backend(RenderBackend::EmptyScene, semantics)
                .map_err(|rejection| rejection.to_string())?;
            let mut executed_composition = ExecutedComposition::default();
            let composition = composition_plan_after_backend(semantics, &executed_composition);
            let attachments = composite_scene_overlays(
                session,
                request,
                empty_scene_frame(request)?,
                markers,
                true,
                false,
            )?;
            finish_composition(&composition, &mut executed_composition)
                .map_err(|error| format!("empty-scene composition contract failed: {error:?}"))?;
            stage.release();
            let (png, pfm) =
                encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
            return Ok(VolumeRenderFrame {
                png,
                mime_type: image_codec.mime_type(),
                codec: image_codec,
                ray_distance_pfm: pfm,
                renderer: "portable-empty",
                native_timings: None,
                portable_gpu_ms: 0.0,
                attachment_ms: 0.0,
                overlay_ms: 0.0,
                encode_ms: 0.0,
                annotation_projection_ms: 0.0,
                cache: Default::default(),
                portable_phases: Default::default(),
            });
        }
        // Prefer Palace's mature native Vulkan runtime when it can represent the scene exactly.
        // The capability check is deliberately narrow. One to four scalar volumes with matched
        // source pyramids may carry independent proper-rigid placements and are integrated in one
        // Palace ray march; a lone scalar may instead be an isosurface. Unsupported geometry
        // stays on the portable ordered-scene renderer rather than silently losing a layer.
        // Keep embedded trace graphs on the native path. Palace composites their projected
        // ribbon triangles against the volume's first-opacity depth attachment on the GPU.
        // The portable renderer can integrate those triangles as ray events, but making that
        // exact translucent ordering the default turned every graph-bearing dataset into a
        // multi-second CPU preparation path even when the graph was modest.
        let native_request = palace_native_scalar_request(session);
        let native_admitted = admit_render_backend(RenderBackend::PalaceNativeScene, semantics);
        if let (Some(service), Some((native_root, transfers)), Ok(_plan)) =
            (palace_native, native_request, native_admitted.as_ref())
        {
            let annotation_projection_started = Instant::now();
            let annotations = palace_annotation_primitives(session, root, size, controls)?;
            let world_annotations = session.world_graph_annotations().cloned();
            let projected_on_gpu = !annotations.is_empty();
            let world_on_gpu = world_annotations.is_some();
            let annotation_projection_ms =
                annotation_projection_started.elapsed().as_secs_f64() * 1_000.0;
            let marker_camera =
                newvolim_portable::routes::session_marker_camera(session, controls)?;
            let mixed_depth_overlays = !markers.masks.is_empty()
                && (!markers.points.is_empty() || !markers.segments.is_empty());
            let native_masks = if mixed_depth_overlays {
                Vec::new()
            } else {
                palace_native_masks(markers).unwrap_or_default()
            };
            let masks_on_gpu = native_masks.len() == markers.masks.len();
            // Points and masks each stay on the GPU independently. Their mixed three-fragment
            // path remains on the exact CPU compositor until Palace and the CPU ray caster share
            // one deterministic depth-order key at near-coincident surfaces. Trails likewise
            // retain the CPU fallback for translucent overlap ordering.
            let native_markers = if markers.masks.is_empty() {
                palace_native_markers(markers, &marker_camera, size)
            } else {
                None
            };
            let points_on_gpu = native_markers.is_some();
            let native_markers = native_markers.unwrap_or_default();
            let overlay_camera = if native_masks.is_empty() && world_annotations.is_none() {
                None
            } else {
                Some(palace_frame::CameraRayBasis {
                    origin: marker_camera.origin,
                    forward: marker_camera.forward,
                    right: marker_camera.right,
                    up: marker_camera.up,
                    focal_scale: marker_camera.focal_scale,
                })
            };
            let markers_need_depth = !markers.segments.is_empty()
                || (!points_on_gpu && !markers.points.is_empty())
                || (!masks_on_gpu && !markers.masks.is_empty());
            let read_depth = markers_need_depth || wants_depth;
            let frame_duration = match render_intent {
                VolumeRenderIntent::Interactive => PALACE_INTERACTIVE_BUDGET,
                VolumeRenderIntent::Settled | VolumeRenderIntent::Final => PALACE_SETTLED_BUDGET,
            };
            let palace_worker_started = Instant::now();
            let native_result = service.render(
                &native_root,
                size,
                controls,
                transfers,
                annotations,
                world_annotations,
                native_masks,
                native_markers,
                overlay_camera,
                ProgressiveFramePolicy {
                    frame_duration,
                    read_depth,
                },
            );
            let palace_worker_ms = palace_worker_started.elapsed().as_secs_f64() * 1_000.0;
            match native_result {
                Ok(native) => {
                    let mut executed_composition = ExecutedComposition::default();
                    if projected_on_gpu {
                        executed_composition.consumed(
                            CompositionSemantic::ProjectedAnnotations,
                            OverlayOwner::Backend,
                        );
                    }
                    if world_on_gpu {
                        executed_composition
                            .consumed(CompositionSemantic::WorldAnnotations, OverlayOwner::Backend);
                    }
                    if points_on_gpu && semantics.marker_points {
                        executed_composition
                            .consumed(CompositionSemantic::MarkerPoints, OverlayOwner::Backend);
                    }
                    if masks_on_gpu && semantics.mask_volumes {
                        executed_composition
                            .consumed(CompositionSemantic::MaskVolumes, OverlayOwner::Backend);
                    }
                    let composition =
                        composition_plan_after_backend(semantics, &executed_composition);
                    // Palace has returned CPU-resident attachments and its dedicated Vulkan
                    // worker is free. Permit the next camera now; overlays and encoding below
                    // run concurrently on this blocking worker.
                    stage.release();
                    let native_timings = native.timings;
                    let renderer = if native.is_final() {
                        "palace-vulkan-final"
                    } else {
                        "palace-vulkan-preview"
                    };
                    let attachment_started = Instant::now();
                    if let Some(native) = native.attachments.portable_frame_attachments() {
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let overlay_started = Instant::now();
                        let mut cpu_markers = markers.clone();
                        if masks_on_gpu {
                            cpu_markers.masks.clear();
                        }
                        if points_on_gpu {
                            cpu_markers.points.clear();
                        }
                        let composite_annotations = !executed_composition
                            .is_consumed(CompositionSemantic::ProjectedAnnotations)
                            || !executed_composition
                                .is_consumed(CompositionSemantic::WorldAnnotations);
                        let attachments = composite_scene_overlays(
                            session,
                            request,
                            native,
                            &cpu_markers,
                            composite_annotations,
                            false,
                        )?;
                        finish_composition(&composition, &mut executed_composition).map_err(
                            |error| format!("native composition contract failed: {error:?}"),
                        )?;
                        let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                        let encode_started = Instant::now();
                        let (png, pfm) = encode_portable_volume_transport(
                            &attachments,
                            wants_depth,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            renderer,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    if !read_depth {
                        composition.verify(&executed_composition).map_err(|error| {
                            format!("native backend omitted required composition: {error:?}")
                        })?;
                        let attachment_ms = attachment_started.elapsed().as_secs_f64() * 1_000.0;
                        let encode_started = Instant::now();
                        let (png, pfm) = encode_palace_volume_transport(
                            &native.attachments,
                            false,
                            image_codec,
                        )?;
                        let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                        return Ok(VolumeRenderFrame {
                            png,
                            mime_type: image_codec.mime_type(),
                            codec: image_codec,
                            ray_distance_pfm: pfm,
                            renderer,
                            native_timings: Some(native_timings),
                            portable_gpu_ms: palace_worker_ms,
                            attachment_ms,
                            overlay_ms: 0.0,
                            encode_ms,
                            annotation_projection_ms,
                            cache: Default::default(),
                            portable_phases: Default::default(),
                        });
                    }
                    eprintln!(
                        "Palace native route returned no depth attachment for {}",
                        root.display()
                    );
                }
                Err(error) => eprintln!(
                    "Palace native route declined {} after capability admission: {error}",
                    root.display()
                ),
            }
        } else if palace_native.is_some() {
            eprintln!(
                "Palace native route capability check declined {}",
                root.display()
            );
        }
        let chunks_before = session.chunk_cache_stats();
        let pages_before = session.page_cache_stats();
        let portable_gpu_before = session.portable_gpu_total_ms();
        let portable_phases_before = session.portable_host_phase_totals();
        let portable_started = Instant::now();
        // The server planner owns fallback order and admits one fully concrete renderer at a
        // time.  Each executor below can only execute or reject that renderer; it cannot choose a
        // scientifically different backend behind the planner's back.
        let portable_candidates = [
            (RenderBackend::PortableDemandScene, RouteRenderer::Demand),
            (RenderBackend::PortableStaticScene, RouteRenderer::Palace),
            (RenderBackend::PortableWgpuScene, RouteRenderer::Native),
        ];
        let mut portable_failures = Vec::new();
        let mut portable_result = None;
        for (backend, renderer) in portable_candidates {
            match admit_render_backend(backend, semantics) {
                Ok(_plan) => match execute_scene_route_frame_for_display_with_markers(
                    session, request, markers, renderer,
                ) {
                    Ok(frame) => {
                        portable_result = Some(Ok(frame));
                        break;
                    }
                    Err(failure) => {
                        let message = failure.to_string();
                        if is_unrenderable(&message) {
                            portable_result = Some(Err(message));
                            break;
                        }
                        portable_failures.push(message);
                    }
                },
                Err(rejection) => portable_failures.push(rejection.to_string()),
            }
        }
        let portable_result = portable_result.unwrap_or_else(|| {
            Err(if portable_failures.is_empty() {
                "no portable backend was admitted".to_owned()
            } else {
                portable_failures.join("; ")
            })
        });
        match portable_result {
            Ok(executed_frame) => {
                let route = executed_frame.renderer;
                let mut executed_composition = executed_frame.backend_composition;
                let composition = composition_plan_after_backend(semantics, &executed_composition);
                let route_ms = portable_started.elapsed().as_secs_f64() * 1_000.0;
                let portable_gpu_ms =
                    (session.portable_gpu_total_ms() - portable_gpu_before).max(0.0);
                let portable_phases_after = session.portable_host_phase_totals();
                let portable_phases = PortablePhaseTelemetry {
                    pack_ms: (portable_phases_after.pack_ms - portable_phases_before.pack_ms)
                        .max(0.0),
                    prepare_ms: (portable_phases_after.prepare_ms
                        - portable_phases_before.prepare_ms)
                        .max(0.0),
                    submit_wait_ms: (portable_phases_after.submit_wait_ms
                        - portable_phases_before.submit_wait_ms)
                        .max(0.0),
                    decode_ms: (portable_phases_after.decode_ms - portable_phases_before.decode_ms)
                        .max(0.0),
                    passes: portable_phases_after
                        .passes
                        .saturating_sub(portable_phases_before.passes),
                };
                let chunks_after = session.chunk_cache_stats();
                let pages_after = session.page_cache_stats();
                let cache = RenderCacheTelemetry {
                    chunk_hits: chunks_after.0.saturating_sub(chunks_before.0),
                    chunk_misses: chunks_after.1.saturating_sub(chunks_before.1),
                    page_hits: pages_after.0.saturating_sub(pages_before.0),
                    page_misses: pages_after.1.saturating_sub(pages_before.1),
                };
                let renderer = match route {
                    RouteRenderer::Demand => "portable-demand",
                    RouteRenderer::Palace => "portable-palace",
                    RouteRenderer::Native => "portable-native",
                };
                let overlay_started = Instant::now();
                let executor_overlays = route.overlay_plan();
                let composite_annotations = !executed_composition
                    .is_consumed(CompositionSemantic::ProjectedAnnotations)
                    || !executed_composition.is_consumed(CompositionSemantic::WorldAnnotations);
                let attachments = composite_scene_overlays(
                    session,
                    request,
                    executed_frame.attachments,
                    markers,
                    composite_annotations,
                    executor_overlays.physical_surfaces_are_integrated,
                )?;
                finish_composition(&composition, &mut executed_composition)
                    .map_err(|error| format!("portable composition contract failed: {error:?}"))?;
                stage.release();
                let overlay_ms = overlay_started.elapsed().as_secs_f64() * 1_000.0;
                let encode_started = Instant::now();
                let (png, pfm) =
                    encode_portable_volume_transport(&attachments, wants_depth, image_codec)?;
                let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
                return Ok(VolumeRenderFrame {
                    png,
                    mime_type: image_codec.mime_type(),
                    codec: image_codec,
                    ray_distance_pfm: pfm,
                    renderer,
                    native_timings: None,
                    portable_gpu_ms,
                    attachment_ms: route_ms,
                    overlay_ms,
                    encode_ms,
                    annotation_projection_ms: 0.0,
                    cache,
                    portable_phases,
                });
            }
            // The store's chunks defeat every route, Vulkan included: report it, do not try.
            Err(portable_error)
                if is_unrenderable(&portable_error)
                    || newvolim_portable::comparison_slice::needs_common_frame(session) =>
            {
                return Err(portable_error);
            }
            Err(portable_error) => {
                // A root-only Vulkan retry cannot preserve the selected source channel, LUT,
                // transfer function, transforms or overlays. Returning the route failure is
                // preferable to a plausible-looking but scientifically different frame.
                return Err(format!(
                    "{portable_error} (no semantics-preserving fallback was admitted)"
                ));
            }
        }
    }
    let attachments = render_palace_native(palace_native, root, size, controls)?;
    stage.release();
    let (png, pfm) = encode_palace_volume_transport(&attachments, wants_depth, image_codec)?;
    Ok(VolumeRenderFrame {
        png,
        mime_type: image_codec.mime_type(),
        codec: image_codec,
        ray_distance_pfm: pfm,
        renderer: "vulkan",
        native_timings: None,
        portable_gpu_ms: 0.0,
        attachment_ms: 0.0,
        overlay_ms: 0.0,
        encode_ms: 0.0,
        annotation_projection_ms: 0.0,
        cache: Default::default(),
        portable_phases: Default::default(),
    })
}

fn render_palace_native(
    service: Option<&PalaceNativeService>,
    root: &Path,
    size: FrameSize,
    controls: CameraControls,
) -> Result<palace_png::FrameAttachments, String> {
    match service {
        Some(service) => service
            .render(
                root,
                size,
                controls,
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
                None,
                ProgressiveFramePolicy::default(),
            )
            .map(|result| result.attachments),
        None => render_local_zarr_with_camera_attachments(root, size, controls)
            .map_err(|error| error.to_string()),
    }
}

struct RenderedOrthogonal {
    png: [Vec<u8>; 3],
    render_ms: f64,
    voxel_shape_xyz: [u32; 3],
    crosshair_xyz: [u32; 3],
    pyramid_levels: Option<[u32; 3]>,
    viewport: bool,
    pyramid_shapes_xyz: Vec<[u32; 3]>,
    voxel_spacing_xyz: [f64; 3],
    spatial_units_xyz: [Option<String>; 3],
    timepoint: u32,
    timepoint_count: u32,
    queue_ms: f64,
    session_prepare_ms: f64,
}

struct RenderedRefinement {
    render_ms: f64,
    renderer: &'static str,
    progress: &'static str,
    native_timings: palace_frame::PersistentRenderTimings,
    queue_ms: f64,
}

enum RenderOutput {
    Volume(RenderedFrame),
    Orthogonal(RenderedOrthogonal),
    Refinement(RenderedRefinement),
}

type RenderResult = Result<RenderOutput, String>;

struct RenderCompletion {
    dispatch_id: u64,
    response: oneshot::Sender<RenderResult>,
    result: RenderResult,
}

/// Signals that one job has finished all serialized GPU/Palace work. Its CPU overlay/encoding
/// tail may still be running, so the dispatcher can overlap that tail with the next GPU frame.
struct RenderStageRelease {
    dispatch_id: u64,
    sender: mpsc::UnboundedSender<u64>,
    released: bool,
}

impl RenderStageRelease {
    fn detached() -> Self {
        let (sender, _receiver) = mpsc::unbounded_channel();
        Self {
            dispatch_id: 0,
            sender,
            released: false,
        }
    }

    fn release(&mut self) {
        if !self.released {
            self.released = true;
            let _ = self.sender.send(self.dispatch_id);
        }
    }
}

impl Drop for RenderStageRelease {
    fn drop(&mut self) {
        self.release();
    }
}

/// Maximum accepted control message. Frame bytes travel server-to-client and are separately
/// bounded by [`MAX_FRAME_PIXELS`]; this limits untrusted JSON before deserialization.
const MAX_SOCKET_REQUEST_BYTES: usize = 64 * 1024;

/// Hard upper bound for one metadata document or chunk served to browser clients. The direct
/// browser page pool is 4 MiB today, but metadata can be larger; callers must not turn this
/// local service into an unbounded file reader.
const MAX_ZARR_ASSET_BYTES: u64 = 16 * 1024 * 1024;

// Defaults are also part of the canonical `FrameRequest`; these local helpers remain for the
// legacy query adapters and binary socket decoder that do not deserialize that DTO directly.
fn default_zoom() -> f32 {
    1.0
}

fn default_slice_axis() -> u32 {
    2
}

fn png_target(width: u32, height: u32, has_ray_distance: bool) -> RenderTarget {
    RenderTarget::new(
        PhysicalExtent::new(width, height).expect("render extent was validated before encoding"),
        ColorFormat::Rgba8Unorm,
        ColorEncoding::Srgb,
        if has_ray_distance {
            DepthAttachment::RayDistanceF32
        } else {
            DepthAttachment::None
        },
    )
    .expect("sRGB RGBA8 PNG transport target is valid")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let auth_db = args
        .auth_db
        .clone()
        .or_else(default_auth_db)
        .ok_or("no writable authentication database path")?;
    if let Some(command) = args.command {
        let auth = AuthStore::open(
            &auth_db,
            false,
            args.secure_cookie,
            args.session_lifetime_hours,
        )?;
        run_admin_command(&auth, command)?;
        return Ok(());
    }
    if args.allow_root.is_empty() {
        return Err("at least one --allow-root is required when serving ROZT".into());
    }
    let auth = AuthStore::open(
        &auth_db,
        args.auth == AuthMode::Required,
        args.secure_cookie,
        args.session_lifetime_hours,
    )?;
    if auth.required() && auth.enabled_user_count()? == 0 {
        eprintln!(
            "warning: login is required but {} has no enabled accounts, so nobody can sign in. \
             Add one with `newvolim-server --auth-db {} users add <name>` or offer guest access \
             with `users guest enable`.",
            auth_db.display(),
            auth_db.display()
        );
    }
    let (render_queue, queue_receiver) = mpsc::channel(8);
    tokio::spawn(render_dispatcher(
        queue_receiver,
        PalaceNativeConfig {
            cpu_cache_bytes: args.palace_cpu_cache_bytes,
            gpu_cache_bytes: args.palace_gpu_cache_bytes,
            cached_datasets: args.palace_cached_datasets,
            devices: args.palace_device,
        },
    ));
    let policy = LocalSourcePolicy::new(args.allow_root)?;
    let output_roots = parse_job_output_roots(
        &args.job_output_root,
        &policy,
        args.allow_job_output_symlinks,
    )?;
    let state_root = args.state_dir.clone().or_else(default_state_dir);
    let collection_catalog = CollectionCatalog::open(state_root.as_deref())?;
    let catalog_index = CatalogIndex::open(state_root.as_deref())?;
    let mut sources = parse_catalog_sources(&args.catalog_source, &args.dataset_dir, &policy)?;
    let dataset_directories = sources
        .iter()
        .filter_map(|source| source.root.clone())
        .collect::<Vec<_>>();
    let mut listing_roots = dataset_directories
        .iter()
        .map(|directory| policy.authorize(directory))
        .collect::<Result<Vec<_>, _>>()?;
    for output in &output_roots {
        if !listing_roots.contains(&output.path) {
            listing_roots.push(output.path.clone());
            sources.push(CatalogSourceConfig {
                id: unique_catalog_source_id(&output.id, &sources, &output.path),
                display_name: output.id.clone(),
                root: Some(output.path.clone()),
                writable: true,
            });
        }
    }
    if !args.dataset.is_empty() {
        sources.push(CatalogSourceConfig {
            id: unique_catalog_source_id("explicit", &sources, Path::new("explicit")),
            display_name: "Explicit datasets".to_owned(),
            root: None,
            writable: true,
        });
    }
    let analysis_roots = if args.analysis_root.is_empty() {
        output_roots.iter().map(|root| root.path.clone()).collect()
    } else {
        args.analysis_root
            .iter()
            .map(|root| policy.authorize(root))
            .collect::<Result<Vec<_>, _>>()?
    };
    let registry_config = RegistryConfig {
        explicit: args.dataset.clone(),
        directories: dataset_directories.clone(),
        output_roots: output_roots.clone(),
        sources: sources.clone(),
        analysis_roots,
        collections: collection_catalog,
        catalog_index: catalog_index.clone(),
        policy: policy.clone(),
        snapshot_path: state_root
            .as_ref()
            .map(|root| root.join("catalog-snapshot.json")),
    };
    // Bind the service without waiting for a recursive walk of every configured data root.
    // The rescan task below performs full dataset and overlay discovery off the async runtime
    // and atomically replaces these initial registries when it finishes.
    let mut datasets = if args.dataset.is_empty() {
        HashMap::new()
    } else {
        parse_dataset_registry(args.dataset, Vec::new(), &[], &policy)?
    };
    let mut overlays = HashMap::new();
    let mut catalog_revision = 0_u64;
    let mut persisted_entries = None;
    let mut persisted_manifests = Vec::new();
    let mut plate_catalog = PlateCatalog::default();
    match catalog_index.load_snapshot::<PersistedCatalogSnapshot>() {
        Ok(Some((revision, snapshot))) => match restore_persisted_catalog(snapshot, &policy) {
            Ok((cached_datasets, cached_overlays, entries, plates, manifests)) => {
                for (name, root) in cached_datasets {
                    datasets.entry(name).or_insert(root);
                }
                overlays = cached_overlays
                    .into_iter()
                    .filter(|(name, _)| datasets.contains_key(name))
                    .collect();
                if !entries.is_empty() {
                    persisted_entries = Some(entries);
                }
                persisted_manifests = manifests;
                catalog_revision = revision;
                plate_catalog = plates;
            }
            Err(message) => eprintln!("persistent catalog ignored: {message}"),
        },
        Ok(None) => {}
        Err(message) => eprintln!("persistent catalog ignored: {message}"),
    }
    if catalog_revision == 0 {
        if let Some(path) = registry_config.snapshot_path.as_deref() {
            match load_catalog_snapshot(path, &policy) {
                Ok((cached_datasets, cached_overlays)) => {
                    for (name, root) in cached_datasets {
                        datasets.entry(name).or_insert(root);
                    }
                    overlays = cached_overlays
                        .into_iter()
                        .filter(|(name, _)| datasets.contains_key(name))
                        .collect();
                }
                Err(message) => eprintln!("catalog snapshot ignored: {message}"),
            }
        }
    }
    if !persisted_manifests.is_empty() {
        if let Err(message) = registry_config
            .collections
            .replace_from_manifests(&persisted_manifests)
        {
            eprintln!("persistent collection catalog ignored: {message}");
        }
    }
    // Re-project the live registry on every start so catalog presentation fixes (such as 0.6
    // scene collapsing) apply immediately even when the filesystem snapshot predates them.
    // Expensive hydrated metadata is still reused by stable dataset ID.
    let persisted_metadata = persisted_entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| entry.metadata.map(|metadata| (entry.name, metadata)))
        .collect::<HashMap<_, _>>();
    let mut dataset_entries = with_overlay_entries(
        dataset_list_entries(&datasets, &sources),
        &datasets,
        &overlays,
        &sources,
    );
    for entry in &mut dataset_entries {
        entry.metadata = persisted_metadata.get(&entry.name).cloned();
    }
    if catalog_revision == 0 {
        hydrate_dataset_metadata(&mut dataset_entries, &datasets, &catalog_index, false);
    }
    let maximum_memory = args.job_max_memory_per_node;
    let mut checkpoint_digests = CheckpointDigestCache::open(state_root.as_deref());
    let sam_checkpoint = args.sam_checkpoint.clone();
    let mut models = Vec::new();
    if let Some(checkpoint) = sam_checkpoint.as_ref() {
        models.push((
            sam2_revision(checkpoint, Sam2Variant::HieraTiny, &mut checkpoint_digests)?,
            checkpoint.clone(),
            BaseModelRuntime::Sam2(Sam2Variant::HieraTiny),
        ));
    }
    for (checkpoint, variant) in [
        (&args.sam2_small_checkpoint, Sam2Variant::HieraSmall),
        (&args.sam2_base_plus_checkpoint, Sam2Variant::HieraBasePlus),
        (&args.sam2_large_checkpoint, Sam2Variant::HieraLarge),
    ] {
        if let Some(checkpoint) = checkpoint {
            models.push((
                sam2_revision(checkpoint, variant, &mut checkpoint_digests)?,
                checkpoint.clone(),
                BaseModelRuntime::Sam2(variant),
            ));
        }
    }
    if let Some(checkpoint) = args.sam1_checkpoint.as_ref() {
        models.push((
            sam1_vit_b_revision(checkpoint, &mut checkpoint_digests)?,
            checkpoint.clone(),
            BaseModelRuntime::Sam1VitB,
        ));
    }
    let cellpose = args
        .cellpose_job_executable
        .clone()
        .zip(args.cellpose_model.clone())
        .map(|(executable, model)| ModelJobConfig {
            executable,
            model,
            weights: None,
        });
    let stardist = args
        .stardist_job_executable
        .clone()
        .zip(args.stardist_model.clone())
        .map(|(executable, model)| ModelJobConfig {
            executable,
            model,
            weights: args.stardist_weights.clone(),
        });
    let slurm = match args.job_backend {
        JobBackendChoice::LocalProcess => None,
        JobBackendChoice::Slurm => Some(SlurmBackendConfig {
            runner: args
                .slurm_runner
                .clone()
                .ok_or("--slurm-runner is required with --job-backend slurm")?,
            sbatch: args
                .slurm_sbatch
                .clone()
                .ok_or("--slurm-sbatch is required with --job-backend slurm")?,
            squeue: args
                .slurm_squeue
                .clone()
                .ok_or("--slurm-squeue is required with --job-backend slurm")?,
            sacct: args
                .slurm_sacct
                .clone()
                .ok_or("--slurm-sacct is required with --job-backend slurm")?,
            scancel: args
                .slurm_scancel
                .clone()
                .ok_or("--slurm-scancel is required with --job-backend slurm")?,
            scontrol: args
                .slurm_scontrol
                .clone()
                .ok_or("--slurm-scontrol is required with --job-backend slurm")?,
            cluster: args.slurm_cluster.clone(),
            partition: args.slurm_partition.clone(),
            account: args.slurm_account.clone(),
            qos: args.slurm_qos.clone(),
            script_preamble: args.slurm_script_preamble.clone(),
            poll_interval_ms: args.slurm_poll_interval_ms,
        }),
    };
    let jobs = JobStore::open(
        args.job_dir
            .or_else(default_job_dir)
            .ok_or("no writable job directory")?,
        maximum_memory,
        args.job_cpus_per_node,
        args.job_gpus_per_node,
        args.job_gpu_kind,
        args.job_wall_time_seconds,
        args.job_scratch_bytes,
        args.job_local_concurrency,
        args.job_local_total_memory.unwrap_or_else(|| {
            maximum_memory.saturating_mul(args.job_local_concurrency.max(1) as u64)
        }),
        args.job_local_gpu_capacity
            .unwrap_or(args.job_gpus_per_node),
        sam_checkpoint,
        args.sam2_small_checkpoint.clone(),
        args.sam2_base_plus_checkpoint.clone(),
        args.sam2_large_checkpoint.clone(),
        args.sam1_checkpoint.clone(),
        cellpose,
        stardist,
        args.registration_job_executable.clone(),
        args.bead_job_executable.clone(),
        slurm,
        output_roots,
    )?;
    let model_catalog = ModelCatalog::new(models, jobs.model_registry_root());
    let mut output_publications = jobs.subscribe_publications();
    let pixel_cache_capacity = (maximum_memory / 4).min(512 * 1024 * 1024);
    let pixels = DatasetPixels::new(maximum_memory, pixel_cache_capacity);
    let sam_masks = match &state_root {
        Some(root) => SamMaskStore::open(root.join("sam-work-areas"))?,
        None => SamMaskStore::default(),
    };
    let annotation_snapshots = match &state_root {
        Some(root) => AnnotationSnapshotStore::open(root.join("annotation-snapshots"))?,
        None => AnnotationSnapshotStore::default(),
    };
    let movies = match &state_root {
        Some(root) => MovieStore::open(root.join("movies"))?,
        None => MovieStore::default(),
    };
    let views = match &state_root {
        Some(root) => ViewStore::open(root.join("views"))?,
        None => ViewStore::default(),
    };
    let uploads = UploadStore::open(
        state_root
            .as_ref()
            .map(|root| root.join("uploads"))
            .unwrap_or_else(|| PathBuf::from("/tmp/rozt-uploads")),
    )?;
    let dataset_versions = DatasetVersionStore::open(state_root.as_deref())?;
    let sessions = SessionStore::with_pixels(pixels)
        .with_dataset_versions(dataset_versions)
        .with_physical_state(
            state_root
                .as_ref()
                .map(|root| root.join("physical-objects")),
        );
    SCIENTIFIC_SESSION_STORE
        .set(sessions.clone())
        .map_err(|_| "scientific session store was initialized twice")?;
    if !sessions.prewarm_portable_renderer() {
        eprintln!("portable WGPU renderer unavailable; CPU fallback remains enabled");
    }
    let catalog_scan = CatalogScanCoordinator::default();
    catalog_scan.initialize(catalog_revision, datasets.len());
    let catalog_identity = CatalogIdentityIndex::build(&datasets, &overlays)?;
    let state = AppState {
        catalog: Arc::new(RwLock::new(Arc::new(LiveCatalogSnapshot {
            identity: catalog_identity,
            datasets,
            overlays,
            fingerprints: HashMap::new(),
            entries: dataset_entries,
            plates: plate_catalog,
            revision: catalog_revision,
        }))),
        catalog_scan,
        registry_config,
        render_queue,
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions,
        annotations: AnnotationStore::default(),
        features: FeatureStore::with_state_root(state_root),
        jobs,
        uploads,
        auth,
        model_catalog,
        sam: args.sam_checkpoint.map(SamWorker::start),
        sam_masks,
        annotation_snapshots,
        movies,
        views,
    };
    let evicting_sessions = state.sessions.clone();
    let invalidating_features = state.features.clone();
    let dataset_change_hook = Arc::new(move |dataset: &DatasetId, root: &Path| {
        evicting_sessions.evict_dataset(dataset.as_str(), root)?;
        invalidating_features.invalidate_roots(&HashSet::from([root.to_owned()]))?;
        Ok(())
    });
    let validating_versions = state.sessions.dataset_versions.clone();
    let input_version_validator = Arc::new(move |dataset: &DatasetId, expected| {
        let current = validating_versions.version(dataset.as_str())?;
        if current == expected {
            Ok(())
        } else {
            Err(format!(
                "current publication is {}, not {}",
                current.0, expected.0
            ))
        }
    });
    state
        .jobs
        .recover(input_version_validator, vec![dataset_change_hook])?;
    let app = app_router(state.clone(), args.cors_origin, args.page_dir);
    // Open the socket before scheduling the expensive recursive metadata scan. This makes the
    // page and health endpoints reachable while the initial registry is populated in the
    // background, even when the configured root is a high-latency network filesystem.
    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    let registry_state = state.clone();
    tokio::spawn(async move {
        // The feature store is new at startup. Do not clear entries that early users load while
        // the authoritative catalog walk is still running; they already came from current disk
        // contents. Explicit rescans and job publications still invalidate discovery below.
        if let Ok(mut status) = registry_state.catalog_scan.status.write() {
            status.running = true;
            status.mode = CatalogScanMode::Incremental;
            status.phase = "queued".into();
            status.started_at_ms = Some(unix_now_ms());
        }
        if let Err((_, message)) = rescan_datasets_impl(
            registry_state.clone(),
            false,
            false,
            CatalogScanMode::Incremental,
        )
        .await
        {
            mark_catalog_scan_failed(&registry_state, message);
        }
        let mut retry_publications = tokio::time::interval(Duration::from_secs(5));
        loop {
            let received = tokio::select! {
                received = output_publications.recv() => Some(received),
                _ = retry_publications.tick() => None,
            };
            let publications = match received {
                None | Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    registry_state.jobs.pending_publications()
                }
                Some(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Some(Ok(publication)) => vec![publication],
            };
            for publication in publications {
                if let Ok(mut status) = registry_state.catalog_scan.status.write() {
                    status.running = true;
                    status.mode = CatalogScanMode::Publication;
                    status.phase = "queued".into();
                    status.started_at_ms = Some(unix_now_ms());
                }
                let publication_id = publication.publication_id.clone();
                match publish_catalog_path(registry_state.clone(), publication).await {
                    Ok(_) => {
                        if let Err(message) =
                            registry_state.jobs.acknowledge_publication(&publication_id)
                        {
                            mark_catalog_scan_failed(&registry_state, message);
                        }
                    }
                    Err((_, message)) => mark_catalog_scan_failed(&registry_state, message),
                }
            }
        }
    });
    axum::serve(listener, app).await?;
    Ok(())
}

fn default_state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .map(|root| root.join("rozt/reviews"))
}

fn default_job_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .map(|root| root.join("rozt/jobs"))
}

fn default_auth_db() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .map(|root| root.join("rozt/auth.sqlite3"))
}

fn run_admin_command(auth: &AuthStore, command: Command) -> Result<(), String> {
    match command {
        Command::Users { command } => match command {
            UserCommand::Add {
                username,
                password_stdin,
                readonly,
            } => auth.add_user(&username, &read_password(password_stdin, true)?, readonly)?,
            UserCommand::Readonly { username, off } => auth.set_readonly(&username, !off)?,
            UserCommand::Guest { command } => match command {
                GuestCommand::Enable { writable } => auth.set_guest(true, writable)?,
                GuestCommand::Disable => auth.set_guest(false, false)?,
            },
            UserCommand::SetPassword {
                username,
                password_stdin,
            } => auth.set_password(&username, &read_password(password_stdin, true)?)?,
            UserCommand::Disable { username } => auth.disable_user(&username)?,
            UserCommand::List => {
                for user in auth.users()? {
                    let mut flags = vec![if user.enabled { "enabled" } else { "disabled" }];
                    if user.readonly {
                        flags.push("readonly");
                    }
                    if user.passwordless {
                        flags.push("passwordless-guest");
                    }
                    println!("{}\t{}", user.username, flags.join(","));
                }
            }
        },
    }
    Ok(())
}

fn read_password(from_stdin: bool, confirm: bool) -> Result<String, String> {
    if from_stdin {
        let mut password = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut password)
            .map_err(|error| format!("read password: {error}"))?;
        return Ok(password.trim_end_matches(['\r', '\n']).to_owned());
    }
    let password = rpassword::prompt_password("Password: ")
        .map_err(|error| format!("read password: {error}"))?;
    if confirm {
        let second = rpassword::prompt_password("Password again: ")
            .map_err(|error| format!("read password confirmation: {error}"))?;
        if password != second {
            return Err("passwords do not match".into());
        }
    }
    Ok(password)
}

fn app_router(
    state: AppState,
    cors_origins: Vec<HeaderValue>,
    page_dir: Option<PathBuf>,
) -> Router {
    let auth = state.auth.clone();
    let router = Router::new()
        .contract_route::<endpoints::Health>(get(health))
        .contract_route::<endpoints::LegacyVesselTracingPreview>(post(vessel_tracing::preview))
        .contract_route::<endpoints::AuthSessionRoute>(get(auth_session))
        .contract_route::<endpoints::AuthLogin>(post(auth_login))
        .contract_route::<endpoints::AuthGuest>(post(auth_guest_login))
        .contract_route::<endpoints::AuthLogout>(post(auth_logout))
        .contract_route::<endpoints::AuthPolicy>(get(auth_policy))
        .contract_route::<endpoints::LegacyModelsList>(get(list_models))
        .contract_route::<endpoints::LegacyModelsAliasSet>(post(set_model_alias))
        .contract_route::<endpoints::LegacyModelsArchiveSet>(post(set_model_archived))
        .contract_route::<endpoints::LegacyModelsPreviewArtifact>(get(get_model_preview_artifact))
        .contract_route::<endpoints::LegacyAnnotationSnapshotsGet>(get(get_annotation_snapshot))
        .contract_route::<endpoints::RenderFrame>(post(render_frame))
        .contract_route::<endpoints::FrameSocket>(get(frame_socket))
        .contract_route::<endpoints::ListDatasets>(get(list_datasets))
        .contract_route::<endpoints::InvalidateDataset>(post(invalidate_dataset))
        .contract_route::<endpoints::CatalogDirectories>(get(list_catalog_directories))
        .contract_route::<endpoints::CatalogCreateDirectory>(post(create_catalog_directory))
        .contract_route::<endpoints::CatalogMove>(post(move_catalog_datasets))
        .contract_route::<endpoints::LegacyDatasetsScanStatus>(
            get(catalog_scan_status).post(rescan_datasets),
        )
        .contract_route::<endpoints::LegacyDatasetsMetadataRefresh>(post(
            refresh_dataset_metadata_catalog,
        ))
        .contract_route::<endpoints::LegacyDatasetsMetadataPatch>(patch(patch_dataset_metadata))
        .contract_route::<endpoints::LegacyCollectionsList>(get(list_collections))
        .contract_route::<endpoints::LegacyCollectionsRescan>(post(rescan_collections))
        .contract_route::<endpoints::LegacyCollectionsGet>(get(get_collection))
        .contract_route::<endpoints::LegacyCollectionsRefreshMetadata>(post(
            refresh_collection_metadata,
        ))
        .contract_route::<endpoints::LegacyCollectionsEmbedding>(get(get_collection_embedding))
        .contract_route::<endpoints::LegacyCollectionsQueryEmbedding>(post(
            query_collection_embedding,
        ))
        .contract_route::<endpoints::LegacyCollectionsQueryHistogram>(post(
            query_collection_histogram,
        ))
        .contract_route::<endpoints::LegacyCollectionsLookupObjects>(post(
            lookup_collection_objects,
        ))
        .contract_route::<endpoints::LegacyCollectionsObjectCrop>(get(get_collection_object_crop))
        .contract_route::<endpoints::ListPlates>(get(list_plates))
        .contract_route::<endpoints::GetPlate>(get(get_plate))
        .contract_route::<endpoints::JobDefinitions>(get(job_definitions))
        .contract_route::<endpoints::LegacyJobsDefinitionsV2>(get(job_definitions_v2))
        .contract_route::<endpoints::LegacyJobsCompatibility>(post(job_definition_compatibility))
        .contract_route::<endpoints::CompatibleJobDefinitionsRoute>(post(
            compatible_job_definitions,
        ))
        .contract_route::<endpoints::CreateJobLaunchDraft>(post(create_job_launch_draft))
        .contract_route::<endpoints::LegacyJobsDraftsGet>(
            get(get_job_launch_draft)
                .patch(patch_job_launch_draft)
                .delete(delete_job_launch_draft),
        )
        .contract_route::<endpoints::SubmitJobBatch>(post(submit_job_batch))
        .contract_route::<endpoints::LegacyJobsBatchGet>(get(job_batch_summary))
        .contract_route::<endpoints::LegacyJobsBatchCancel>(post(cancel_job_batch))
        .contract_route::<endpoints::LegacyJobsOutputRoots>(get(job_output_roots))
        .contract_route::<endpoints::LegacyUploadsCreate>(post(create_upload))
        .contract_route::<endpoints::LegacyUploadsStatus>(get(get_upload).delete(delete_upload))
        .contract_route::<endpoints::LegacyUploadsComplete>(post(complete_upload))
        .contract_route::<endpoints::LegacyUploadsAppend>(
            put(append_upload).layer(DefaultBodyLimit::max(UPLOAD_CHUNK_SIZE)),
        )
        .contract_route::<endpoints::ListJobs>(get(list_jobs))
        .contract_route::<endpoints::SubmitJob>(post(submit_job))
        .contract_route::<endpoints::JobProjection>(get(job_projection))
        .contract_route::<endpoints::LegacyJobsProjections>(get(job_projection_notifications))
        .contract_route::<endpoints::LegacyJobsNotifications>(get(job_notifications))
        .contract_route::<endpoints::LegacyJobsClearCompleted>(delete(clear_completed_jobs))
        .contract_route::<endpoints::JobDetailRoute>(get(job_detail).delete(clear_job))
        .contract_route::<endpoints::LegacyJobsProgress>(get(job_progress))
        .contract_route::<endpoints::LegacyJobsEvents>(get(job_events))
        .contract_route::<endpoints::LegacyJobsStdout>(get(job_stdout))
        .contract_route::<endpoints::LegacyJobsStderr>(get(job_stderr))
        .contract_route::<endpoints::LegacyJobsArtifact>(get(job_artifact))
        .contract_route::<endpoints::LegacyJobsCancel>(post(cancel_job))
        .contract_route::<endpoints::LegacyJobsPause>(post(pause_job))
        .contract_route::<endpoints::LegacyJobsResume>(post(resume_job))
        .contract_route::<endpoints::LegacyJobsApprove>(post(approve_job_review))
        .contract_route::<endpoints::LegacyJobsReject>(post(reject_job_review))
        .contract_route::<endpoints::LegacyJobsPreview>(get(job_label_preview))
        .contract_route::<endpoints::LegacyJobsPreviewTile>(get(job_label_preview_tile))
        .contract_route::<endpoints::LegacyJobsPreviewPlaneTile>(get(job_label_preview_plane_tile))
        .contract_route::<endpoints::LegacyJobsRetryCleanup>(post(retry_job_cleanup))
        .contract_route::<endpoints::LegacyJobsRetry>(post(retry_job))
        .contract_route::<endpoints::LegacyDatasetZarr>(get(read_zarr_asset))
        .contract_route::<endpoints::LegacyDatasetTile>(get(dataset_xy_tile))
        .contract_route::<endpoints::LegacyDatasetsThumbnail>(get(dataset_thumbnail))
        .contract_route::<endpoints::LegacyDatasetImageDescriptor>(get(dataset_image_descriptor))
        .contract_route::<endpoints::LegacyDatasetMetadataGet>(
            get(dataset_image_metadata).put(replace_dataset_image_metadata),
        )
        .contract_route::<endpoints::LegacyDatasetPlaneTile>(get(dataset_plane_tile))
        .contract_route::<endpoints::LegacyDatasetFeatures>(get(dataset_features))
        .contract_route::<endpoints::LegacyAnnotationSnapshotsList>(
            get(list_annotation_snapshots).post(create_annotation_snapshot),
        )
        .contract_route::<endpoints::LegacyMoviesList>(get(list_movies).post(create_movie))
        .contract_route::<endpoints::LegacyMoviesGet>(
            get(get_movie).put(update_movie).delete(delete_movie),
        )
        .contract_route::<endpoints::LegacyMoviesThumbnail>(get(movie_keyframe_thumbnail))
        .contract_route::<endpoints::LegacyBookmarksList>(get(list_bookmarks).post(create_bookmark))
        .contract_route::<endpoints::LegacyBookmarksGet>(
            get(get_bookmark)
                .put(update_bookmark)
                .delete(delete_bookmark),
        )
        .contract_route::<endpoints::LegacyBookmarksShare>(post(share_bookmark))
        .contract_route::<endpoints::LegacySharedViewsList>(
            get(list_shared_views).post(share_current_view),
        )
        .contract_route::<endpoints::LegacySharedViewsGet>(
            get(get_shared_view).delete(revoke_shared_view),
        )
        .contract_route::<endpoints::LegacySamWorkAreaList>(
            get(list_sam_work_areas).post(create_sam_work_area),
        )
        .contract_route::<endpoints::LegacySamWorkAreaRead>(
            get(get_sam_work_area)
                .patch(update_sam_work_area)
                .delete(delete_sam_work_area),
        )
        .contract_route::<endpoints::LegacySamWorkAreaPreview>(get(get_sam_work_area_preview))
        .contract_route::<endpoints::LegacySamWorkAreaClear>(delete(clear_sam_work_area))
        .contract_route::<endpoints::LegacySamPreview>(post(sam_preview))
        .contract_route::<endpoints::LegacySamMaskSessionCreate>(post(create_sam_mask_session))
        .contract_route::<endpoints::LegacySamMaskSessionEdit>(
            patch(patch_sam_mask_session)
                .delete(delete_sam_mask_session)
                .layer(DefaultBodyLimit::max(MAX_SAM_MASK_PATCH_BYTES)),
        )
        .contract_route::<endpoints::LegacySamAccept>(post(sam_accept))
        .contract_route::<endpoints::LegacySamPropagationStart>(post(sam_start_propagation))
        .contract_route::<endpoints::LegacySamPropagationStatus>(
            get(sam_propagation_status).delete(sam_cancel_propagation),
        )
        .contract_route::<endpoints::LegacySamPropagationSlice>(get(sam_propagation_slice))
        .contract_route::<endpoints::LegacySamPropagationCorrect>(post(sam_correct_propagation))
        .contract_route::<endpoints::LegacySamPropagationCommit>(post(sam_commit_propagation))
        .contract_route::<endpoints::LegacyLabelsTile>(get(dataset_label_tile))
        .contract_route::<endpoints::LegacyLabelsPlaneTile>(get(dataset_label_plane_tile))
        .contract_route::<endpoints::LegacyLabelsRawPlaneTile>(
            get(dataset_label_plane_ids).layer(
                CompressionLayer::new()
                    .gzip(true)
                    .zstd(true)
                    .quality(CompressionLevel::Fastest),
            ),
        )
        .contract_route::<endpoints::LegacyLabelsValue>(get(dataset_label_value))
        .contract_route::<endpoints::LegacyObjectsQuery>(
            get(dataset_objects).layer(
                CompressionLayer::new()
                    .gzip(true)
                    .zstd(true)
                    .quality(CompressionLevel::Fastest),
            ),
        )
        .contract_route::<endpoints::LegacyObjectsRow>(get(dataset_object_row))
        .contract_route::<endpoints::TrackingTrack>(get(dataset_tracking_track))
        .contract_route::<endpoints::TrackingLineage>(get(dataset_tracking_lineage))
        .contract_route::<endpoints::TrackingOverview>(get(dataset_tracking_overview))
        .contract_route::<endpoints::TrackingAnnotations>(get(dataset_lineage_annotations))
        .contract_route::<endpoints::TrackingAnnotationsMutate>(patch(
            mutate_dataset_lineage_annotations,
        ))
        .contract_route::<endpoints::TrackingResolve>(get(dataset_tracking_resolve))
        .contract_route::<endpoints::TrackingTrails>(get(dataset_tracking_trails))
        .contract_route::<endpoints::TrackingSeries>(get(dataset_tracking_series))
        .contract_route::<endpoints::TrackingSeriesBatch>(post(dataset_tracking_series_batch))
        .contract_route::<endpoints::TrackingBand>(get(dataset_tracking_band))
        .contract_route::<endpoints::TrackingEdits>(post(mutate_dataset_tracking))
        .contract_route::<endpoints::LegacyObjectsItem>(get(dataset_object_item))
        .contract_route::<endpoints::LegacyObjectsReview>(
            get(dataset_object_review).patch(mutate_dataset_object_review),
        )
        .contract_route::<endpoints::ObjectGatePlot>(post(dataset_object_gate_plot))
        .contract_route::<endpoints::ObjectGateEvaluate>(post(dataset_object_gate_evaluate))
        .contract_route::<endpoints::ObjectExport>(post(dataset_object_export))
        .contract_route::<endpoints::ObjectReviewFromGate>(post(
            mutate_dataset_object_review_from_gate,
        ))
        .contract_route::<endpoints::LegacySegmentationsTrash>(axum::routing::delete(
            trash_dataset_segmentation,
        ))
        .contract_route::<endpoints::LegacyLabelsReview>(
            get(dataset_label_review).patch(mutate_dataset_label_review),
        )
        .contract_route::<endpoints::LegacyLabelsReviewItem>(get(dataset_label_review_item))
        .contract_route::<endpoints::SegmentMapStatusRoute>(get(dataset_segment_map))
        .contract_route::<endpoints::SegmentMapMerge>(post(merge_dataset_segments))
        .contract_route::<endpoints::SegmentMapUndo>(post(undo_dataset_segment_map))
        .contract_route::<endpoints::SegmentMapRedo>(post(redo_dataset_segment_map))
        .contract_route::<endpoints::SegmentMapSplit>(post(split_dataset_segment))
        .contract_route::<endpoints::SegmentMapDetach>(post(detach_dataset_fragment))
        .contract_route::<endpoints::LegacyLabelsPaint>(post(paint_dataset_label))
        .contract_route::<endpoints::SegmentInfoRoute>(get(dataset_segment_info))
        .contract_route::<endpoints::LegacySegmentationsTrashList>(get(dataset_segmentation_trash))
        .contract_route::<endpoints::LegacySegmentationsRestore>(post(restore_dataset_segmentation))
        .contract_route::<endpoints::LegacyDatasetRegions>(get(dataset_region_counts))
        .contract_route::<endpoints::LegacyDatasetPlaneProfile>(get(dataset_plane_profile))
        .contract_route::<endpoints::LegacyDisplayChannels>(
            get(dataset_channels).post(set_dataset_channel),
        )
        .contract_route::<endpoints::LegacyAnnotationsInstanceSources>(get(
            instance_annotation_layers,
        ))
        .contract_route::<endpoints::LegacyAnnotationsInstanceOwners>(get(
            instance_annotation_owners,
        ))
        .contract_route::<endpoints::LegacyDatasetImageGroup>(get(dataset_image_group))
        .contract_route::<endpoints::LegacyDisplayLayerAdd>(post(add_dataset_layer))
        .contract_route::<endpoints::LegacyDisplayLayersState>(put(set_dataset_image_display_state))
        .contract_route::<endpoints::LegacyDisplayLayerRemove>(axum::routing::delete(
            remove_dataset_layer,
        ))
        .contract_route::<endpoints::LegacyDisplayLayerVisibility>(put(
            set_dataset_layer_visibility,
        ))
        .contract_route::<endpoints::LegacyDisplayLayerOrder>(put(move_dataset_layer))
        .contract_route::<endpoints::LegacyDisplayLayerTransform>(put(set_dataset_layer_transform))
        .contract_route::<endpoints::LegacyDisplayLayerPlacement>(put(set_dataset_layer_placement))
        .contract_route::<endpoints::LegacyDisplayComparisonRestore>(post(restore_image_comparison))
        .contract_route::<endpoints::LegacyDisplayInstanceOverlays>(post(dataset_instance_overlays))
        .contract_route::<endpoints::LegacyObjectsMarkers3d>(get(dataset_object_markers))
        .contract_route::<endpoints::LegacyPhysicalObjectsList>(
            get(physical_objects)
                .post(import_physical_objects)
                .delete(clear_physical_objects)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .contract_route::<endpoints::LegacyPhysicalObjectsDisplay>(
            patch(edit_physical_object).delete(remove_physical_object),
        )
        .contract_route::<endpoints::LegacyAnnotationsLayers>(
            get(annotation_layers).post(create_annotation_layer),
        )
        .contract_route::<endpoints::LegacyAnnotationsProjection>(get(annotation_projection))
        .contract_route::<endpoints::LegacyLandmarksSurfacePick>(post(landmark_surface_pick))
        .contract_route::<endpoints::LegacyAnnotationsRoiTables>(get(annotation_roi_tables))
        .contract_route::<endpoints::LegacyAnnotationsRoiImport>(post(import_annotation_roi))
        .contract_route::<endpoints::LegacyAnnotationsLayer>(
            get(annotation_layer)
                .post(add_annotation)
                .delete(delete_annotation_layer)
                .layer(DefaultBodyLimit::max(
                    annotation_store::MAX_ANNOTATION_BYTES,
                )),
        )
        .contract_route::<endpoints::LegacyAnnotationsGeojsonExport>(
            get(export_annotation_geojson)
                .put(import_annotation_geojson)
                .layer(DefaultBodyLimit::max(
                    annotation_store::MAX_ANNOTATION_BYTES,
                )),
        )
        .contract_route::<endpoints::LegacyAnnotationsStateReplace>(
            put(replace_annotation_state).layer(DefaultBodyLimit::max(
                annotation_store::MAX_ANNOTATION_BYTES,
            )),
        )
        .contract_route::<endpoints::LegacyDisplayAnnotationVisibility>(put(
            set_annotation_visibility,
        ))
        .contract_route::<endpoints::LegacyAnnotationsSave>(post(save_annotation_layer))
        .contract_route::<endpoints::LegacyAnnotationsSaveTo>(post(save_annotation_to))
        .contract_route::<endpoints::LegacyAnnotationsSaveRoi>(post(save_annotation_roi))
        .contract_route::<endpoints::LegacyAnnotationsRenest>(post(renest_annotation_layer))
        .contract_route::<endpoints::LegacyAnnotationsUpdate>(
            put(update_annotation)
                .delete(delete_annotation)
                .layer(DefaultBodyLimit::max(
                    annotation_store::MAX_ANNOTATION_BYTES,
                )),
        )
        .contract_route::<endpoints::LegacyAnnotationsDetach>(post(detach_annotation))
        .contract_route::<endpoints::GetSceneSettings>(get(dataset_settings))
        .contract_route::<endpoints::SetSceneSettings>(post(set_dataset_settings))
        .contract_route::<endpoints::LegacyPortableScene>(get(browser_scene))
        .contract_route::<endpoints::LegacyPortablePlan>(get(browser_scene_plan))
        .contract_route::<endpoints::LegacyPortableSourcePlan>(get(browser_source_plan))
        .contract_route::<endpoints::LegacyPortableRays>(get(browser_scene_rays))
        .contract_route::<endpoints::LegacyPortableChunks>(
            post(browser_scene_chunks).layer(
                CompressionLayer::new()
                    .gzip(true)
                    .zstd(true)
                    .quality(CompressionLevel::Fastest),
            ),
        )
        .contract_route::<endpoints::LegacyPortableSourceChunks>(
            post(browser_source_chunks).layer(
                CompressionLayer::new()
                    .gzip(true)
                    .zstd(true)
                    .quality(CompressionLevel::Fastest),
            ),
            // A route layer, so the gate sees the matched route pattern it looks the policy up by.
        )
        .route_layer(middleware::from_fn_with_state(auth, auth_gate))
        .route_layer(middleware::from_fn(isolate_view_recipe))
        .route_layer(middleware::from_fn(canonicalize_api_error_response))
        .with_state(state)
        .layer(
            CorsLayer::new()
                .allow_origin(cors_origins)
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                ])
                .allow_headers([
                    header::CONTENT_TYPE,
                    HeaderName::from_static("x-rozt-view"),
                    HeaderName::from_static(auth_store::CSRF_HEADER_NAME),
                ])
                .allow_credentials(true),
        );
    match page_dir {
        // Static files only where no API route matched; `index.html` for directory requests.
        Some(dir) => router
            .fallback_service(ServeDir::new(dir))
            // Trunk fingerprints assets and replaces index.html atomically. Revalidation keeps a
            // browser from pairing a cached index with assets removed by a later build. Static
            // files still use conditional requests, so an unchanged 50 MiB Wasm file returns 304.
            .layer(SetResponseHeaderLayer::overriding(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache"),
            )),
        None => router,
    }
}

type ApiError = (StatusCode, String);

/// Legacy handlers still return `(StatusCode, String)`. Normalize that single remaining adapter
/// boundary so every HTTP API failure has the canonical, machine-readable protocol shape while
/// handlers are migrated independently. JSON failures already produced by typed handlers pass
/// through unchanged.
async fn canonicalize_api_error_response(request: Request<Body>, next: Next) -> Response {
    let response = next.run(request).await;
    if !(response.status().is_client_error() || response.status().is_server_error())
        || response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/json"))
    {
        return response;
    }

    let status = response.status();
    let (mut parts, body) = response.into_parts();
    let message = axum::body::to_bytes(body, 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
        .filter(|message| !message.trim().is_empty())
        .unwrap_or_else(|| {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_owned()
        });
    let code = match status {
        StatusCode::BAD_REQUEST => "badRequest",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "notFound",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payloadTooLarge",
        StatusCode::TOO_MANY_REQUESTS => "tooManyRequests",
        status if status.is_server_error() => "serverError",
        _ => "requestFailed",
    };
    let body = serde_json::to_vec(&newvolim_protocol::ApiProblem::new(code, message))
        .expect("ApiProblem is serializable");
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Response::from_parts(parts, Body::from(body))
}

fn annotation_dataset(state: &AppState, dataset: &str) -> Result<PathBuf, ApiError> {
    // Review data belongs to the overlay, not to its immutable source image.
    state.resolve_features(dataset)
}

type AnnotationLayerResponse = newvolim_protocol::AnnotationLayerWire<Vec<QuPathAnnotation>>;

async fn annotation_layers(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<AnnotationLayerResponse>>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .layers(&dataset, &root)
        .map(|layers| Json(layers.iter().map(AnnotationLayer::wire).collect()))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn create_annotation_layer(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(body): Json<AnnotationLayerCreateRequest>,
) -> Result<Json<AnnotationLayerResponse>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let source_revision = state
        .sessions
        .revision_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .create(
            &dataset,
            &root,
            body.name,
            body.kind,
            source_revision,
            body.coordinate_system,
        )
        .map(|layer| Json(layer.wire()))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn annotation_layer(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<Json<AnnotationLayerResponse>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| Ok(item.clone()))
        .map(|layer| Json(layer.wire()))
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn delete_annotation_layer(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<StatusCode, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .remove_layer(&dataset, &root, layer)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn physical_objects(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<physical_object_store::Document>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .list(&root, &session)
        .map(Json)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
}
async fn import_physical_objects(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(document): Json<physical_object_store::Document>,
) -> Result<Json<physical_object_store::Document>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .merge(&root, &session, document)
        .map(Json)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
}
async fn clear_physical_objects(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<physical_object_store::Document>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .clear(&root, &session)
        .map(Json)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
}
async fn edit_physical_object(
    State(state): State<AppState>,
    AxumPath((dataset, id)): AxumPath<(String, u64)>,
    Json(edit): Json<physical_object_store::DisplayEdit>,
) -> Result<Json<physical_object_store::Document>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .edit(&root, &session, id, edit)
        .map(Json)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
}

async fn remove_physical_object(
    State(state): State<AppState>,
    AxumPath((dataset, id)): AxumPath<(String, u64)>,
) -> Result<Json<physical_object_store::Document>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    state
        .sessions
        .physical_objects
        .remove(&root, &session, id)
        .map(Json)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
}

#[derive(Deserialize)]
struct AnnotationVisibility {
    visible: bool,
}

async fn set_annotation_visibility(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(body): Json<AnnotationVisibility>,
) -> Result<Json<AnnotationLayerResponse>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            item.visible = body.visible;
            Ok(item.clone())
        })
        .map(|layer| Json(layer.wire()))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn add_annotation(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(body): Json<QuPathAnnotation>,
) -> Result<Json<QuPathAnnotation>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.add(body))
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn update_annotation(
    State(state): State<AppState>,
    AxumPath((dataset, layer, id)): AxumPath<(String, u64, u64)>,
    Json(body): Json<QuPathAnnotation>,
) -> Result<Json<QuPathAnnotation>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.update(id, body))
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn delete_annotation(
    State(state): State<AppState>,
    AxumPath((dataset, layer, id)): AxumPath<(String, u64, u64)>,
) -> Result<StatusCode, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.remove(id))
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn detach_annotation(
    State(state): State<AppState>,
    AxumPath((dataset, layer, id)): AxumPath<(String, u64, u64)>,
) -> Result<StatusCode, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| item.detach(id))
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn renest_annotation_layer(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<StatusCode, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            item.renest();
            Ok(())
        })
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn save_annotation_layer(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<Json<String>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .save(&dataset, &root, layer)
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

#[derive(Deserialize)]
struct AnnotationSaveTarget {
    target: String,
}

async fn save_annotation_to(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(body): Json<AnnotationSaveTarget>,
) -> Result<Json<AnnotationSaveReport>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .save_to(&dataset, &root, layer, &session, &body.target)
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn save_annotation_roi(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<Json<RoiSaveReport>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .save_roi_csv(&dataset, &root, layer, &session)
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn annotation_roi_tables(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<RoiTableSummary>>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    AnnotationStore::roi_tables(&root)
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn import_annotation_roi(
    State(state): State<AppState>,
    AxumPath((dataset, name)): AxumPath<(String, String)>,
) -> Result<Json<AnnotationLayerResponse>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &state.resolve_dataset(&dataset)?)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .annotations
        .import_roi_table(&dataset, &root, &session, &name)
        .map(|layer| Json(layer.wire()))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn export_annotation_geojson(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<([(axum::http::HeaderName, &'static str); 1], Vec<u8>), ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    let bytes = state
        .annotations
        .edit(&dataset, &root, layer, |item| {
            qupath_geojson::write(&item.annotations).map_err(|error| error.to_string())
        })
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(([(header::CONTENT_TYPE, "application/geo+json")], bytes))
}

async fn import_annotation_geojson(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    body: axum::body::Bytes,
) -> Result<Json<AnnotationLayerResponse>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .replace_from_geojson(&dataset, &root, layer, &body)
        .map(|layer| Json(layer.wire()))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn replace_annotation_state(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(items): Json<Vec<QuPathAnnotation>>,
) -> Result<Json<AnnotationLayerResponse>, ApiError> {
    let root = annotation_dataset(&state, &dataset)?;
    state
        .annotations
        .edit(&dataset, &root, layer, |current| {
            current.replace_items(items)?;
            Ok(current.clone())
        })
        .map(|layer| Json(layer.wire()))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnnotationDatasetSource {
    dataset_id: String,
    source_revision: String,
    layers: Vec<annotation_store::AnnotationLayer>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnnotationImageInstance {
    layer_id: u64,
    instance_id: String,
    dataset_id: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InstanceAnnotationSources {
    sources: Vec<AnnotationDatasetSource>,
    instances: Vec<AnnotationImageInstance>,
}

/// Native annotations are transferred once per source, not copied into a comparison dataset.
async fn instance_annotation_layers(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<InstanceAnnotationSources>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    let mut instances = Vec::new();
    for image in session.layer_channels() {
        if seen.insert(image.dataset_id.clone()) {
            let root = state.resolve_features(&image.dataset_id)?;
            let layers = state
                .annotations
                .layers(&image.dataset_id, &root)
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
            sources.push(AnnotationDatasetSource {
                dataset_id: image.dataset_id.clone(),
                source_revision: image.source_revision.clone(),
                layers,
            });
        }
        instances.push(AnnotationImageInstance {
            layer_id: image.layer_id,
            instance_id: image.instance_id,
            dataset_id: image.dataset_id,
        });
    }
    Ok(Json(InstanceAnnotationSources { sources, instances }))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceAnnotationQuery {
    recipe: Option<String>,
    annotation_visibility: Option<String>,
}

async fn instance_annotation_owners(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<InstanceAnnotationQuery>,
) -> Result<Json<Vec<(u64, newvolim_protocol::ImageAnnotationOwner)>>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let mut session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    apply_tile_recipe(&mut session, query.recipe.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let visibility: Option<Vec<newvolim_protocol::MovieLayerState>> = query
        .annotation_visibility
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let roots = state.catalog_snapshot()?.overlays.clone();
    bind_instance_annotations(
        &mut session,
        &state.sessions,
        &state.annotations,
        &roots,
        visibility.as_deref(),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let mut rows = session
        .instance_annotation_owners()
        .iter()
        .map(|(id, owner)| (id.0, owner.clone()))
        .collect::<Vec<_>>();
    rows.sort_by_key(|r| r.0);
    Ok(Json(rows))
}

/// Build ephemeral display geometry for every loaded image instance while all
/// native annotations remain in their owning dataset's coordinate system/store.
fn scene_layer_transform(
    value: newvolim_protocol::LayerTransformValue,
) -> newvolim_scene::LayerTransform {
    newvolim_scene::LayerTransform {
        scale: value.scale,
        translation: value.translation,
        placement: value.placement,
    }
}

fn bind_instance_annotations(
    session: &mut LocalSession,
    sessions: &SessionStore,
    annotations: &AnnotationStore,
    roots: &HashMap<String, PathBuf>,
    scene_layers: Option<&[newvolim_protocol::MovieLayerState]>,
) -> Result<(), String> {
    let binding_started = Instant::now();
    let images = session.layer_channels();
    let mut revisions = Vec::new();
    for image in images.iter().filter(|image| image.visible) {
        let image_root = PathBuf::from(&image.source_path);
        let annotation_root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        revisions.push((
            image.dataset_id.clone(),
            annotation_root.to_string_lossy().into_owned(),
            annotations.revision(&image.dataset_id, annotation_root)?,
        ));
    }
    let binding_key = serde_json::to_vec(&(&images, &revisions, scene_layers.unwrap_or_default()))
        .map_err(|error| format!("annotation binding cache key: {error}"))?;
    let revisions_ms = binding_started.elapsed().as_secs_f64() * 1_000.0;
    if let Some(prepared) = annotations.cached_prepared_binding(&binding_key) {
        session.install_prepared_annotation_binding(&prepared);
        return Ok(());
    }
    if let Some(display) = annotations.cached_binding(&binding_key) {
        // The common image-only interaction must not clone and rebuild the complete Scene just
        // to install an already-known empty annotation list. Registered physical surfaces use
        // the high ID namespace and are intentionally ignored by this check.
        if display.is_empty()
            && session
                .annotations()
                .iter()
                .all(|annotation| annotation.id.0 >= (1_u64 << 31))
        {
            return Ok(());
        }
        session
            .set_instance_annotation_display(display.as_ref().clone())
            .map_err(|error| error.to_string())?;
        annotations.cache_prepared_binding(binding_key, session.clone());
        return Ok(());
    }

    let mut display = Vec::new();
    for image in images {
        if !image.visible {
            continue;
        }
        let image_root = PathBuf::from(&image.source_path);
        let annotation_root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        let layers_started = Instant::now();
        let layers = annotations.layers(&image.dataset_id, annotation_root)?;
        let layers_ms = layers_started.elapsed().as_secs_f64() * 1_000.0;
        let mut native = sessions.session_for(&image.dataset_id, &image_root)?;
        // Source calibration and fallback channel colour belong to the image instance, not to
        // individual graph primitives. `layer_channels()` also computes storage diagnostics;
        // doing that inside the primitive loop made a 37k-segment cold binding take 45 seconds.
        let source_transform = native
            .layer_channels()
            .into_iter()
            .find(|summary| summary.layer_id == 0)
            .ok_or("annotation source calibration is absent")?
            .source_transform;
        let fallback_color = image
            .channels
            .first()
            .filter(|channel| channel.color_srgb != [255; 3])
            .map(|channel| channel.color_srgb);
        for layer in layers {
            let key = format!("annotation:{}:{}", image.instance_id, layer.id);
            let visible = scene_layers
                .and_then(|layers| {
                    layers.iter().find(|s| {
                        s.stable_key == key
                            || (image.instance_id == "primary"
                                && s.stable_key == format!("annotation:{}", layer.id))
                    })
                })
                .map_or(layer.visible, |state| state.visible);
            if !visible {
                continue;
            }
            for item in layer.annotations.iter() {
                if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
                    if graph.coordinate_system.dataset_id != image.dataset_id
                        || graph.coordinate_system.source_revision != image.source_revision
                    {
                        return Err(
                            "trace graph belongs to a different source image revision".into()
                        );
                    }
                }
            }
            let layer_started = Instant::now();
            native
                .set_qupath_annotations(&layer.annotations)
                .map_err(|e| e.to_string())?;
            let geometry_ms = layer_started.elapsed().as_secs_f64() * 1_000.0;
            let copy_started = Instant::now();
            let implicit_color_ids = layer
                .annotations
                .iter()
                .filter(|annotation| annotation.effective_color().is_none())
                .map(|annotation| annotation.id)
                .collect::<HashSet<_>>();
            for original in native
                .annotations()
                .iter()
                .filter(|a| a.id.0 < (1u64 << 31))
            {
                let Some(source_id) = native.source_annotation_id(original.id) else {
                    continue;
                };
                let landmark = native.is_landmark_annotation(original.id);
                let mut annotation = original.clone();
                annotation.geometry = annotation.geometry.mapped_between_images(
                    scene_layer_transform(source_transform),
                    scene_layer_transform(image.transform),
                );
                if implicit_color_ids.contains(&source_id) {
                    if let Some(color) = fallback_color {
                        annotation.color_srgb = color;
                    }
                }
                let owner = newvolim_protocol::ImageAnnotationOwner {
                    instance_id: image.instance_id.clone(),
                    image_layer_id: image.layer_id,
                    dataset_id: image.dataset_id.clone(),
                    source_revision: image.source_revision.clone(),
                    annotation_layer_id: layer.id,
                    annotation_id: source_id,
                };
                let through_volume = native.graph_volume_mode(original.id);
                display.push((annotation, landmark, through_volume, owner));
            }
            let copy_ms = copy_started.elapsed().as_secs_f64() * 1_000.0;
            if geometry_ms + copy_ms >= 100.0 {
                eprintln!(
                    "annotation cold binding layer={} geometry={geometry_ms:.1}ms copy={copy_ms:.1}ms output={}",
                    layer.name,
                    display.len()
                );
            }
        }
        if layers_ms >= 100.0 {
            eprintln!(
                "annotation cold binding dataset={} load={layers_ms:.1}ms layers",
                image.dataset_id
            );
        }
    }
    let display = Arc::new(display);
    annotations.cache_binding(binding_key.clone(), display.clone());
    if display.is_empty()
        && session
            .annotations()
            .iter()
            .all(|annotation| annotation.id.0 >= (1_u64 << 31))
    {
        return Ok(());
    }
    let install_started = Instant::now();
    session
        .set_instance_annotation_display(display.as_ref().clone())
        .map_err(|e| e.to_string())?;
    let install_ms = install_started.elapsed().as_secs_f64() * 1_000.0;
    let total_ms = binding_started.elapsed().as_secs_f64() * 1_000.0;
    if total_ms >= 100.0 {
        eprintln!(
            "annotation cold binding complete revisions={revisions_ms:.1}ms install={install_ms:.1}ms total={total_ms:.1}ms annotations={}",
            display.len()
        );
    }
    annotations.cache_prepared_binding(binding_key, session.clone());
    Ok(())
}

async fn annotation_projection(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<SceneQuery>,
) -> Result<Json<Vec<u32>>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let size = FrameSize::new(query.width, query.height)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [query.orbit_x, query.orbit_y],
        zoom: query.zoom,
        orientation: parse_orientation_query(query.orientation.as_deref())?,
        focus_xyz: parse_focus_query(query.focus_xyz.as_deref())?,
    }
    .validate()
    .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let mut session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    apply_tile_recipe(&mut session, query.recipe.as_deref())
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let roots = state.catalog_snapshot()?.overlays.clone();
    let visibility: Option<Vec<newvolim_protocol::MovieLayerState>> = query
        .annotation_visibility
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("annotation visibility: {e}"),
            )
        })?;
    bind_instance_annotations(
        &mut session,
        &state.sessions,
        &state.annotations,
        &roots,
        visibility.as_deref(),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    newvolim_portable::routes::project_session_annotation_words(&session, &root, size, controls)
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn landmark_surface_pick(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::LandmarkSurfacePickRequest>,
) -> Result<Json<newvolim_protocol::LandmarkSurfacePickResponse>, ApiError> {
    validate_render_extent(request.width, request.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if request.pixel[0] >= request.width || request.pixel[1] >= request.height {
        return Err((
            StatusCode::BAD_REQUEST,
            "pick pixel is outside the frame".into(),
        ));
    }
    if request.targets.is_empty() || request.targets.len() > 4 {
        return Err((
            StatusCode::BAD_REQUEST,
            "surface pick requires between one and four displayed isosurfaces".into(),
        ));
    }
    let mut unique_targets = HashSet::new();
    if request.targets.iter().any(|target| {
        !target.isosurface_value.is_finite()
            || !unique_targets.insert((target.layer_id, target.channel))
    }) {
        return Err((
            StatusCode::BAD_REQUEST,
            "surface pick targets must be unique and have finite values".into(),
        ));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [0, 0],
        zoom: request.zoom,
        orientation: Some(request.orientation),
        focus_xyz: request.focus_xyz,
    }
    .validate()
    .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let root = annotation_dataset(&state, &dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let result = scoped_blocking(move || {
        let draw = NativePortableDrawRequest {
            orientation: controls.orientation,
            focus_xyz: controls.focus_xyz,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: size.width,
            height: size.height,
            orbit_x: controls.orbit_delta[0],
            orbit_y: controls.orbit_delta[1],
            zoom: controls.zoom,
        };
        let index = request.pixel[1] as usize * request.width as usize + request.pixel[0] as usize;
        let mut nearest = None;
        let mut failures = Vec::new();
        for target in &request.targets {
            let mut candidate = session.clone();
            if let Err(error) = candidate.retain_isosurface_target(
                LayerId(target.layer_id),
                target.channel,
                target.isosurface_value,
            ) {
                failures.push(error.to_string());
                continue;
            }
            let frame = match scene_route_frame(&candidate, draw) {
                Ok(frame) => frame,
                Err(error) => {
                    failures.push(error);
                    continue;
                }
            };
            let Some(&distance) = frame.attachments.first_opacity_distance.get(index) else {
                failures.push("renderer omitted the selected pixel depth".into());
                continue;
            };
            if !distance.is_finite()
                || nearest
                    .as_ref()
                    .is_some_and(|(held, _, _)| distance >= *held)
            {
                continue;
            }
            let Some(ray) = frame.rays.get(index) else {
                failures.push("renderer omitted the selected pixel ray".into());
                continue;
            };
            nearest = Some((distance, *ray, *target));
        }
        let Some((distance, ray, target)) = nearest else {
            return Err(if failures.len() == request.targets.len() {
                format!(
                    "could not test displayed isosurfaces: {}",
                    failures.join("; ")
                )
            } else {
                "the selected pixel does not hit a displayed isosurface".into()
            });
        };
        let physical_xyz = std::array::from_fn(|axis| {
            ray.origin[axis] + ray.direction[axis] * f64::from(distance)
        });
        let picked_image = session
            .layer_channels()
            .into_iter()
            .find(|layer| layer.layer_id == target.layer_id)
            .ok_or("picked image instance is absent")?;
        let voxel_xyz = scene_layer_transform(picked_image.transform).world_to_voxel(physical_xyz);
        Ok(newvolim_protocol::LandmarkSurfacePickResponse {
            request_id: request.request_id,
            physical_xyz,
            voxel_xyz,
            layer_id: target.layer_id,
            channel: target.channel,
            isosurface_value: target.isosurface_value,
        })
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "landmark surface picker stopped unexpectedly".into(),
        )
    })?
    .map_err(|message| (StatusCode::UNPROCESSABLE_ENTITY, message))?;
    Ok(Json(result))
}

/// Every image layer's channels of a dataset's portable session, as the desktop's
/// `layer_channels` command reports them.
async fn dataset_channels(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let session = scoped_blocking(move || state.sessions.session_for(&dataset, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(Json(session.layer_channels()))
}

async fn dataset_image_descriptor(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<DatasetImageDescriptor>, (StatusCode, String)> {
    let (dataset_id, _, root) = state.resolve_dataset_record(&dataset)?;
    let publication = state
        .sessions
        .dataset_versions
        .version(dataset_id.as_str())
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
        .try_into()
        .map_err(|message: &'static str| (StatusCode::INTERNAL_SERVER_ERROR, message.to_owned()))?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let source_revision = sessions.revision_for(&dataset, &root)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| "dataset has no spatial shape".to_owned())?;
        let voxel_shape_xyz = shape.map(|value| {
            u32::try_from(value).map_err(|_| "dataset spatial shape exceeds u32".to_owned())
        });
        let voxel_shape_xyz = [
            voxel_shape_xyz[0].clone()?,
            voxel_shape_xyz[1].clone()?,
            voxel_shape_xyz[2].clone()?,
        ];
        let (voxel_spacing_xyz, spatial_units_xyz) = session
            .spatial_calibration()
            .map_err(|error| error.to_string())?;
        Ok(DatasetImageDescriptor {
            dataset_id: dataset_id.0,
            publication,
            source_revision,
            voxel_shape_xyz,
            pyramid_shapes_xyz: portable_pyramid_shapes_xyz(&session)?,
            voxel_spacing_xyz,
            spatial_units_xyz,
            timepoint_count: session.timepoint_count(),
            layers: session.layer_channels(),
        })
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "image descriptor task failed".to_owned(),
        )
    })?
    .map(Json)
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

fn protocol_metadata_property(
    value: blockflow::image_metadata::ImageMetadataProperty,
) -> newvolim_protocol::ImageMetadataProperty {
    use blockflow::image_metadata::ImageMetadataProperty as B;
    use newvolim_protocol::ImageMetadataProperty as P;
    match value {
        B::Categorical {
            value,
            display_name,
            unit,
            description,
        } => P::Categorical {
            value,
            display_name,
            unit,
            description,
        },
        B::String {
            value,
            display_name,
            unit,
            description,
        } => P::String {
            value,
            display_name,
            unit,
            description,
        },
        B::Boolean {
            value,
            display_name,
            unit,
            description,
        } => P::Boolean {
            value,
            display_name,
            unit,
            description,
        },
        B::Integer {
            value,
            display_name,
            unit,
            description,
        } => P::Integer {
            value,
            display_name,
            unit,
            description,
        },
        B::Float {
            value,
            display_name,
            unit,
            description,
        } => P::Float {
            value,
            display_name,
            unit,
            description,
        },
    }
}

fn blockflow_metadata_document(
    value: newvolim_protocol::ImageMetadataDocument,
) -> Result<blockflow::image_metadata::ImageMetadataDocument, String> {
    serde_json::from_value(serde_json::to_value(value).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())
}

fn protocol_metadata_document(
    value: blockflow::image_metadata::ImageMetadataDocument,
) -> newvolim_protocol::ImageMetadataDocument {
    newvolim_protocol::ImageMetadataDocument {
        schema_version: value.schema_version,
        properties: value
            .properties
            .into_iter()
            .map(|(key, value)| (key, protocol_metadata_property(value)))
            .collect(),
        provenance: value
            .provenance
            .map(|value| newvolim_protocol::ImageMetadataProvenance {
                writer: value.writer,
                updated_at_ms: value.updated_at_ms,
            }),
    }
}

fn resolved_image_group(root: &Path) -> Result<PathBuf, String> {
    blockflow::ome_zarr::resolve_ome_image_group(root).map_err(|error| error.to_string())
}

fn catalog_metadata(root: &Path) -> DatasetCatalogMetadata {
    let loaded = (|| -> Result<DatasetCatalogMetadata, String> {
        let image_group = resolved_image_group(root)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let metadata_path = if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        };
        let writable = std::fs::metadata(metadata_path)
            .map(|metadata| !metadata.permissions().readonly())
            .unwrap_or(false);
        Ok(DatasetCatalogMetadata {
            revision: snapshot.revision,
            writable,
            properties: protocol_metadata_document(snapshot.document).properties,
            error: None,
        })
    })();
    loaded.unwrap_or_else(|error| DatasetCatalogMetadata {
        revision: String::new(),
        writable: false,
        properties: BTreeMap::new(),
        error: Some(error),
    })
}

fn refresh_catalog_entry(state: &AppState, dataset: &str, metadata: DatasetCatalogMetadata) {
    let Ok(_gate) = state.catalog_scan.gate.lock() else {
        return;
    };
    if let Ok(current) = state.catalog_snapshot() {
        let mut next = (*current).clone();
        if let Some(entry) = next.entries.iter_mut().find(|entry| entry.name == dataset) {
            entry.metadata = Some(metadata.clone());
        }
        let _ = state.install_catalog(next);
    }
    if let Ok(root) = state.resolve_dataset(dataset) {
        if let Ok(signature) = catalog_index::metadata_signature(&root) {
            let _ = state
                .registry_config
                .catalog_index
                .save_metadata(&root, &signature, &metadata);
        }
    }
    if let Err(message) = persist_live_catalog_snapshot(state) {
        eprintln!("persist catalog metadata update: {message}");
    }
}

fn metadata_property_kind(property: &newvolim_protocol::ImageMetadataProperty) -> &'static str {
    use newvolim_protocol::ImageMetadataProperty::*;
    match property {
        Categorical { .. } => "categorical",
        String { .. } => "string",
        Boolean { .. } => "boolean",
        Integer { .. } => "integer",
        Float { .. } => "float",
    }
}

fn metadata_property_value(property: &newvolim_protocol::ImageMetadataProperty) -> String {
    use newvolim_protocol::ImageMetadataProperty::*;
    match property {
        Categorical { value, .. } | String { value, .. } => value.clone(),
        Boolean { value, .. } => value.to_string(),
        Integer { value, .. } => value.to_string(),
        Float { value, .. } => value.to_string(),
    }
}

fn metadata_key_summaries(entries: &[DatasetListEntry]) -> Vec<ImageMetadataKeySummary> {
    let mut summaries = BTreeMap::<String, (String, usize, HashSet<String>, bool)>::new();
    for metadata in entries.iter().filter_map(|entry| entry.metadata.as_ref()) {
        for (key, property) in &metadata.properties {
            let kind = metadata_property_kind(property).to_owned();
            let value = metadata_property_value(property);
            let summary = summaries
                .entry(key.clone())
                .or_insert_with(|| (kind.clone(), 0, HashSet::new(), false));
            summary.1 += 1;
            summary.3 |= summary.0 != kind;
            if summary.2.len() < 128 {
                summary.2.insert(value);
            }
        }
    }
    summaries
        .into_iter()
        .map(
            |(key, (property_type, present, values, inconsistent_type))| {
                let mut values = values.into_iter().collect::<Vec<_>>();
                values.sort();
                ImageMetadataKeySummary {
                    key,
                    property_type,
                    present,
                    values,
                    inconsistent_type,
                }
            },
        )
        .collect()
}

async fn dataset_image_metadata(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<newvolim_protocol::DatasetImageMetadata>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let update_state = state.clone();
    let update_dataset = dataset.clone();
    let response = scoped_blocking(move || {
        let image_group = resolved_image_group(&root)?;
        let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
            .map_err(|error| error.to_string())?;
        let writable = std::fs::metadata(if image_group.join("zarr.json").is_file() {
            image_group.join("zarr.json")
        } else {
            image_group.join(".zattrs")
        })
        .map(|metadata| !metadata.permissions().readonly())
        .unwrap_or(false);
        Ok(newvolim_protocol::DatasetImageMetadata {
            dataset_id: dataset,
            revision: snapshot.revision,
            writable,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        })
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    refresh_catalog_entry(
        &update_state,
        &update_dataset,
        DatasetCatalogMetadata {
            revision: response.revision.clone(),
            writable: response.writable,
            properties: response.document.properties.clone(),
            error: None,
        },
    );
    Ok(Json(response))
}

async fn replace_dataset_image_metadata(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::ReplaceImageMetadataRequest>,
) -> Result<Json<newvolim_protocol::DatasetImageMetadata>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let update_state = state.clone();
    let update_dataset = dataset.clone();
    let response = scoped_blocking(move || {
        let image_group = resolved_image_group(&root)?;
        let replacement = blockflow_metadata_document(request.document)?;
        let snapshot = blockflow::image_metadata::replace_image_metadata(
            &image_group,
            Some(&request.expected_revision),
            &replacement,
        )
        .map_err(|error| error.to_string())?;
        Ok(newvolim_protocol::DatasetImageMetadata {
            dataset_id: dataset,
            revision: snapshot.revision,
            writable: true,
            document: protocol_metadata_document(snapshot.document),
            standard_fields: Default::default(),
        })
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message: String| {
        let status = if message.contains("revision conflict") {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        (status, message)
    })?;
    refresh_catalog_entry(
        &update_state,
        &update_dataset,
        DatasetCatalogMetadata {
            revision: response.revision.clone(),
            writable: response.writable,
            properties: response.document.properties.clone(),
            error: None,
        },
    );
    Ok(Json(response))
}

async fn patch_dataset_metadata(
    State(state): State<AppState>,
    Json(request): Json<BulkImageMetadataPatchRequest>,
) -> Result<Json<BulkImageMetadataPatchResponse>, ApiError> {
    if request.dataset_ids.is_empty() || request.dataset_ids.len() > 10_000 {
        return Err((
            StatusCode::BAD_REQUEST,
            "bulk metadata edit needs 1 to 10000 datasets".into(),
        ));
    }
    let unique = request.dataset_ids.iter().collect::<HashSet<_>>();
    if unique.len() != request.dataset_ids.len() {
        return Err((StatusCode::BAD_REQUEST, "duplicate dataset ID".into()));
    }
    let operation_key = match &request.operation {
        ImageMetadataPatchOperation::Set { key, .. }
        | ImageMetadataPatchOperation::Remove { key } => key,
    };
    let valid_key = !operation_key.is_empty()
        && operation_key.as_bytes()[0].is_ascii_lowercase()
        && operation_key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    if !valid_key {
        return Err((StatusCode::BAD_REQUEST, "invalid metadata key".into()));
    }

    let worker_state = state.clone();
    let results = scoped_blocking(move || {
        let dataset_ids = request.dataset_ids;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let collected = Mutex::new(Vec::with_capacity(dataset_ids.len()));
        let workers = dataset_ids.len().min(8).max(1);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let dataset_ids = &dataset_ids;
                let next = &next;
                let collected = &collected;
                let expected = &request.expected_revisions;
                let operation = &request.operation;
                let worker_state = &worker_state;
                scope.spawn(move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(dataset_id) = dataset_ids.get(index) else {
                        break;
                    };
                    let result = patch_one_dataset_metadata(
                        worker_state,
                        dataset_id.clone(),
                        expected.get(dataset_id),
                        operation,
                    );
                    if let Ok(mut collected) = collected.lock() {
                        collected.push((index, result));
                    }
                });
            }
        });
        let mut collected = collected.into_inner().unwrap_or_default();
        collected.sort_by_key(|(index, _)| *index);
        collected
            .into_iter()
            .map(|(_, result)| result)
            .collect::<Vec<ImageMetadataPatchResult>>()
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    for result in &results {
        if let Some(metadata) = &result.metadata {
            refresh_catalog_entry(&state, &result.dataset_id, metadata.clone());
        }
    }
    Ok(Json(BulkImageMetadataPatchResponse { results }))
}

fn patch_one_dataset_metadata(
    state: &AppState,
    dataset_id: String,
    expected: Option<&String>,
    operation: &ImageMetadataPatchOperation,
) -> ImageMetadataPatchResult {
    let fail = |status, message| ImageMetadataPatchResult {
        dataset_id: dataset_id.clone(),
        status,
        metadata: None,
        message: Some(message),
    };
    let Some(expected) = expected else {
        return fail(
            ImageMetadataPatchStatus::Error,
            "missing expected revision".into(),
        );
    };
    let root = match state.resolve_dataset(&dataset_id) {
        Ok(root) => root,
        Err((_, message)) => return fail(ImageMetadataPatchStatus::Error, message),
    };
    let image_group = match resolved_image_group(&root) {
        Ok(root) => root,
        Err(message) => return fail(ImageMetadataPatchStatus::Error, message),
    };
    let current = match blockflow::image_metadata::read_image_metadata(&image_group) {
        Ok(snapshot) => snapshot,
        Err(error) => return fail(ImageMetadataPatchStatus::Error, error.to_string()),
    };
    if &current.revision != expected {
        return fail(
            ImageMetadataPatchStatus::Conflict,
            format!("revision conflict: current {}", current.revision),
        );
    }
    let mut document = protocol_metadata_document(current.document);
    match operation {
        ImageMetadataPatchOperation::Set { key, property } => {
            document.properties.insert(key.clone(), property.clone());
        }
        ImageMetadataPatchOperation::Remove { key } => {
            document.properties.remove(key);
        }
    }
    let replacement = match blockflow_metadata_document(document) {
        Ok(document) => document,
        Err(message) => return fail(ImageMetadataPatchStatus::Error, message),
    };
    let next = match blockflow::image_metadata::replace_image_metadata(
        &image_group,
        Some(expected),
        &replacement,
    ) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let message = error.to_string();
            let status = if message.contains("revision conflict") {
                ImageMetadataPatchStatus::Conflict
            } else if message.contains("Permission denied") || message.contains("read-only") {
                ImageMetadataPatchStatus::ReadOnly
            } else {
                ImageMetadataPatchStatus::Error
            };
            return fail(status, message);
        }
    };
    let status = if next.revision == current.revision {
        ImageMetadataPatchStatus::Unchanged
    } else {
        ImageMetadataPatchStatus::Updated
    };
    let protocol = protocol_metadata_document(next.document);
    ImageMetadataPatchResult {
        dataset_id,
        status,
        metadata: Some(DatasetCatalogMetadata {
            revision: next.revision,
            writable: true,
            properties: protocol.properties,
            error: None,
        }),
        message: None,
    }
}

fn scene_settings(session: &LocalSession) -> SceneSettings {
    SceneSettings {
        depth_scale: session.depth_scale(),
        timepoint: session.timepoint(),
        timepoint_count: session.timepoint_count(),
        time_selection_policy: session.time_selection_policy(),
    }
}

async fn dataset_settings(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<SceneSettings>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let session = scoped_blocking(move || state.sessions.session_for(&dataset, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(Json(scene_settings(&session)))
}

async fn set_dataset_settings(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(settings): Json<SceneSettings>,
) -> Result<Json<SceneSettings>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_settings(&dataset, &root, settings))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "settings task failed".to_owned(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
        .map(Json)
}

/// The camera for a browser scene packet; the same controls a frame request carries.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SceneQuery {
    #[serde(default)]
    annotation_visibility: Option<String>,
    #[serde(default)]
    recipe: Option<String>,
    width: u32,
    height: u32,
    #[serde(default)]
    orbit_x: i32,
    #[serde(default)]
    orbit_y: i32,
    #[serde(default = "default_zoom")]
    zoom: f32,
    #[serde(default)]
    orientation: Option<String>,
    #[serde(default)]
    focus_xyz: Option<String>,
}

/// Everything a browser uploads to run the desktop's scene shader itself, byte for byte what
/// the desktop's recorder would upload for the same session and camera: the WGSL, the four
/// static pages (bindings 0–3), the metadata + LUT + residency words (4), the rays (5), the
/// 16-word uniform (7), the request-table capacity whose buffer starts as all `0xFFFFFFFF` (8),
/// and the output word count (6) with the workgroup count. Word arrays are little-endian `u32`,
/// base64. Every chunk of each layer's level is resident, so one dispatch renders the whole
/// scene; the levels are the ones the demand route would choose for this camera.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserScenePacket {
    shader: &'static str,
    width: u32,
    height: u32,
    levels: Vec<u32>,
    params: [u32; 16],
    pages: [String; 4],
    scene_data: String,
    rays: String,
    request_capacity: u32,
    output_words: u32,
    workgroups: u32,
}

fn words_base64(words: &[u32]) -> String {
    STANDARD.encode(
        words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect::<Vec<_>>(),
    )
}

fn browser_scene_packet(
    session: &LocalSession,
    size: FrameSize,
    controls: CameraControls,
) -> Result<BrowserScenePacket, String> {
    let request = NativePortableDrawRequest {
        orientation: controls.orientation,
        focus_xyz: controls.focus_xyz,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: size.width,
        height: size.height,
        orbit_x: controls.orbit_delta[0],
        orbit_y: controls.orbit_delta[1],
        zoom: controls.zoom,
    };
    // The camera's levels, stepped coarser until the whole level fits the static pages.
    let (input, table, _, levels) = full_level_scene_inputs_fitting(session, request)?;
    let dispatch = palace_wgpu::scene_dvr_dispatch(&input, Some(&table), 4_096, 16)?;
    Ok(BrowserScenePacket {
        shader: palace_wgpu::SCENE_DVR_SHADER,
        width: size.width,
        height: size.height,
        levels,
        params: dispatch.params,
        pages: std::array::from_fn(|index| words_base64(&dispatch.pages[index])),
        scene_data: words_base64(&dispatch.scene_data),
        rays: words_base64(&dispatch.rays),
        request_capacity: u32::try_from(dispatch.request_capacity)
            .map_err(|_| "request table is too large for the wire".to_owned())?,
        output_words: u32::try_from(dispatch.output_words)
            .map_err(|_| "output is too large for the wire".to_owned())?,
        workgroups: dispatch.workgroups,
    })
}

/// Client residency, step one: the plan for a camera — layers, channels, tags, owners,
/// transfers, step, the levels chosen (or those given as `levels=a,b`) — without pages or rays.
async fn browser_scene_plan(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<ScenePlanQuery>,
) -> Result<Json<newvolim_residency::ScenePlan>, (StatusCode, String)> {
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(&mut session, query.recipe.as_deref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        demand_scene_plan_only(&session, request, levels.as_deref())
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "plan task failed".to_owned(),
        )
    })?
    .map_err(|message| (scene_error_status(&message), message))
    .map(Json)
}

async fn browser_source_plan(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<ScenePlanQuery>,
) -> Result<Json<newvolim_residency::SourcePlan>, (StatusCode, String)> {
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let levels = levels.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "source-plan requires one explicit pyramid level per visible image".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        if let Some(timepoint) = query.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        apply_tile_recipe(&mut session, query.recipe.as_deref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        source_chunk_plan_only(&session, request, &levels)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "source plan task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
    .map(Json)
}

/// Client residency, step two: the rays for a camera as little-endian `u32` words, eight per
/// pixel (origin, direction, near, far as `f32` bits), binary.
async fn browser_scene_rays(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<ScenePlanQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let (request, levels, excluded_channels, isosurfaces) = scene_plan_request(&query)?;
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let words = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_tile_recipe(&mut session, query.recipe.as_deref())?;
        exclude_volume_channels(&mut session, &excluded_channels)?;
        set_volume_isosurfaces(&mut session, &isosurfaces)?;
        demand_scene_plan(&session, request, levels.as_deref())
            .map(|(_, rays)| newvolim_residency::ray_words(&rays))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "rays task failed".to_owned(),
        )
    })?
    .map_err(|message| (scene_error_status(&message), message))?;
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )],
        words_le_bytes(&words),
    ))
}

/// Client residency, step three: the words of the chunks the shader missed. The body names one
/// layer, level and source channel and the chunk grid coordinates; the reply is binary, in
/// request order: per chunk a `u32` word count, then the words, little-endian.
async fn browser_scene_chunks(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(body): Json<SceneChunksRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let chunks = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        source_chunk_service::read_words(&mut session, &body)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "chunks task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let mut bytes = Vec::new();
    for words in &chunks {
        bytes.extend_from_slice(&(words.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&words_le_bytes(words));
    }
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        )],
        bytes,
    ))
}

/// Native-width source chunks for the 2D compositor. One response has one scalar type and keeps
/// request order: `RZC1`, scalar tag, three reserved bytes, chunk count, then for every chunk an
/// element count followed by tightly packed little-endian elements.
async fn browser_source_chunks(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(body): Json<SourcePlaneChunksRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let started = Instant::now();
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let (scalar, chunks) = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        source_chunk_service::read_plane(&mut session, &body)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "source chunks task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0;

    let encode_started = Instant::now();
    let scalar = SourceChunkScalar::try_from(scalar as u8)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let bytes = encode_source_chunks_binary(scalar, &chunks)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
    let server_timing = HeaderValue::try_from(format!(
        "source;dur={source_ms:.3}, encode;dur={encode_ms:.3}, chunks;desc=\"{}\"",
        chunks.len()
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode source timing header".to_owned(),
        )
    })?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        bytes,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScenePlanQuery {
    #[serde(default)]
    recipe: Option<String>,
    width: u32,
    height: u32,
    #[serde(default)]
    timepoint: Option<u32>,
    #[serde(default)]
    orbit_x: i32,
    #[serde(default)]
    orbit_y: i32,
    #[serde(default = "default_zoom")]
    zoom: f32,
    #[serde(default)]
    orientation: Option<String>,
    #[serde(default)]
    focus_xyz: Option<String>,
    /// Comma-separated pyramid levels per visible layer; omitted, the camera chooses.
    #[serde(default)]
    levels: Option<String>,
    /// `layer_id:source_index` pairs disabled only in this volume request.
    #[serde(default)]
    excluded_channels: Option<String>,
    /// `layer_id:source_index:raw_isovalue` entries.
    #[serde(default)]
    isosurfaces: Option<String>,
}

/// A store that no route can draw is a property of the data, not of the request.
fn scene_error_status(message: &str) -> StatusCode {
    if is_unrenderable(message) {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn scene_plan_request(
    query: &ScenePlanQuery,
) -> Result<
    (
        NativePortableDrawRequest,
        Option<Vec<u32>>,
        Vec<(u64, usize)>,
        Vec<(u64, usize, f32)>,
    ),
    (StatusCode, String),
> {
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let levels = match &query.levels {
        None => None,
        Some(text) => Some(
            text.split(',')
                .map(|level| {
                    level.trim().parse::<u32>().map_err(|_| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!("levels {text:?} are not integers"),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    let excluded_channels = query
        .excluded_channels
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(|text| {
            let entries = text.split(',').collect::<Vec<_>>();
            if entries.len() > 1_024 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "excludedChannels has more than 1024 entries".to_owned(),
                ));
            }
            entries
                .into_iter()
                .map(|entry| {
                    let (layer, channel) = entry.split_once(':').ok_or_else(|| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!("excluded channel {entry:?} is not layer:channel"),
                        )
                    })?;
                    Ok((
                        layer.parse::<u64>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!("excluded channel layer {layer:?} is not an integer"),
                            )
                        })?,
                        channel.parse::<usize>().map_err(|_| {
                            (
                                StatusCode::BAD_REQUEST,
                                format!("excluded channel index {channel:?} is not an integer"),
                            )
                        })?,
                    ))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let isosurfaces = query
        .isosurfaces
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(|text| {
            let entries = text.split(',').collect::<Vec<_>>();
            if entries.len() > 1_024 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "isosurfaces has more than 1024 entries".to_owned(),
                ));
            }
            entries
                .into_iter()
                .map(|entry| {
                    let mut fields = entry.split(':');
                    let layer = fields.next().unwrap_or_default();
                    let channel = fields.next().unwrap_or_default();
                    let value = fields.next().unwrap_or_default();
                    if fields.next().is_some() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            format!("isosurface {entry:?} is not layer:channel:value"),
                        ));
                    }
                    let layer = layer.parse::<u64>().map_err(|_| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!("invalid isosurface layer {layer:?}"),
                        )
                    })?;
                    let channel = channel.parse::<usize>().map_err(|_| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!("invalid isosurface channel {channel:?}"),
                        )
                    })?;
                    let value = value.parse::<f32>().map_err(|_| {
                        (
                            StatusCode::BAD_REQUEST,
                            format!("invalid isosurface value {value:?}"),
                        )
                    })?;
                    if !value.is_finite() {
                        return Err((
                            StatusCode::BAD_REQUEST,
                            "isosurface value must be finite".to_owned(),
                        ));
                    }
                    Ok((layer, channel, value))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    Ok((
        NativePortableDrawRequest {
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: query.width,
            height: query.height,
            orbit_x: query.orbit_x,
            orbit_y: query.orbit_y,
            zoom: query.zoom,
            orientation: parse_orientation_query(query.orientation.as_deref())?,
            focus_xyz: parse_focus_query(query.focus_xyz.as_deref())?,
        },
        levels,
        excluded_channels,
        isosurfaces,
    ))
}

/// Apply a volume-only channel mask to a per-request session clone. Its scene is independent;
/// decoded chunks and packed pages remain shared with the dataset session.
fn exclude_volume_channels(
    session: &mut LocalSession,
    excluded: &[(u64, usize)],
) -> Result<(), String> {
    for &(layer_id, source_index) in excluded {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("volume exclusion refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!(
                    "volume exclusion refers to absent channel {source_index} in layer {layer_id}"
                )
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: false,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("excluded channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                    isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn set_volume_isosurfaces(
    session: &mut LocalSession,
    isosurfaces: &[(u64, usize, f32)],
) -> Result<(), String> {
    for &(layer_id, source_index, isovalue) in isosurfaces {
        let layers = session.layer_channels();
        let layer = layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .ok_or_else(|| format!("isosurface refers to absent layer {layer_id}"))?;
        let (channel_index, channel) = layer
            .channels
            .iter()
            .enumerate()
            .find(|(_, channel)| channel.source_index == source_index)
            .ok_or_else(|| {
                format!("isosurface refers to absent channel {source_index} in layer {layer_id}")
            })?;
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer_id),
                channel_index,
                newvolim_scene::ChannelState {
                    enabled: channel.enabled,
                    color_srgb: channel.color_srgb,
                    window: newvolim_scene::ChannelWindow::new(
                        channel.window_start,
                        channel.window_end,
                    )
                    .map_err(|error| format!("isosurface channel window: {error:?}"))?,
                    opacity: channel.opacity,
                    inverted: channel.inverted,
                    volume_mode: newvolim_scene::ChannelVolumeMode::Isosurface,
                    isosurface_value: isovalue,
                },
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn parse_orientation_query(value: Option<&str>) -> Result<Option<[f32; 4]>, (StatusCode, String)> {
    let Some(value) = value else { return Ok(None) };
    let components = value
        .split(',')
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "orientation must be four finite XYZW numbers".to_owned(),
            )
        })?;
    let quaternion: [f32; 4] = components.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "orientation must have four XYZW components".to_owned(),
        )
    })?;
    if quaternion.iter().any(|component| !component.is_finite()) {
        return Err((
            StatusCode::BAD_REQUEST,
            "orientation must be finite".to_owned(),
        ));
    }
    Ok(Some(quaternion))
}

fn parse_focus_query(value: Option<&str>) -> Result<Option<[f32; 3]>, (StatusCode, String)> {
    let Some(value) = value else { return Ok(None) };
    let components = value
        .split(',')
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "focusXyz must be three normalized XYZ numbers".to_owned(),
            )
        })?;
    let focus: [f32; 3] = components.try_into().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "focusXyz must have three XYZ components".to_owned(),
        )
    })?;
    if focus
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "focusXyz must be within 0..=1".to_owned(),
        ));
    }
    Ok(Some(focus))
}

fn words_le_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

async fn browser_scene(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<SceneQuery>,
) -> Result<Json<BrowserScenePacket>, (StatusCode, String)> {
    validate_render_extent(query.width, query.height, RenderView::Volume)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let size = FrameSize::new(query.width, query.height)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [query.orbit_x, query.orbit_y],
        zoom: query.zoom,
        orientation: parse_orientation_query(query.orientation.as_deref())?,
        focus_xyz: parse_focus_query(query.focus_xyz.as_deref())?,
    }
    .validate()
    .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_tile_recipe(&mut session, query.recipe.as_deref())?;
        browser_scene_packet(&session, size, controls)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "scene task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
    .map(Json)
}

/// Siblings share a container, not necessarily a field of view. Offer explicit selection;
/// never automatically overlay equal-shaped images from different sites.
async fn dataset_image_group(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<image_group::GroupImage>>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let registered = {
        let snapshot = state.catalog_snapshot()?;
        snapshot
            .datasets
            .iter()
            .filter(|(name, _)| !snapshot.overlays.contains_key(*name))
            .map(|(name, root)| (name.clone(), root.clone()))
            .collect()
    };
    scoped_blocking(move || image_group::sibling_images(&root, registered))
        .await
        .map(Json)
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "image group task failed".to_owned(),
            )
        })
}

async fn add_dataset_layer(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(layer): Json<ImageInstanceAddRequest>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let layer_root = state.resolve_dataset(&layer.dataset_id)?;
    let source_revision = state
        .sessions
        .revision_for(&layer.dataset_id, &layer_root)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let layer_dataset = layer.dataset_id;
    let instance_id = layer.instance_id;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        sessions.add_layer(
            &dataset,
            &root,
            &layer_dataset,
            &layer_root,
            &source_revision,
            &instance_id,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
    .map(Json)
}

async fn remove_dataset_layer(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.remove_layer(&dataset, &root, layer))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
        .map(Json)
}

async fn move_dataset_layer(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(edit): Json<ImageInstanceOrderEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.move_layer(&dataset, &root, layer, edit.direction))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
        .map(Json)
}

async fn set_dataset_layer_transform(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(edit): Json<ImageInstanceTransformEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        sessions.set_layer_translation(&dataset, &root, layer, edit.translation_xyz)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
    .map(Json)
}

fn physical_length_scale(unit: &str) -> Option<f64> {
    match unit.trim().to_ascii_lowercase().as_str() {
        "meter" | "metre" | "m" => Some(1.),
        "millimeter" | "millimetre" | "mm" => Some(1e-3),
        "micrometer" | "micrometre" | "um" | "µm" => Some(1e-6),
        "nanometer" | "nanometre" | "nm" => Some(1e-9),
        _ => None,
    }
}

fn validated_image_placement(
    session: &LocalSession,
    layer_id: u64,
    edit: &newvolim_protocol::ImageInstancePlacementEdit,
) -> Result<newvolim_scene::RigidPlacement, String> {
    let layers = session.layer_channels();
    let primary = layers
        .iter()
        .find(|l| l.instance_id == "primary")
        .ok_or("scene has no primary image reference")?;
    let target = layers
        .iter()
        .find(|l| l.layer_id == layer_id)
        .ok_or("image instance is absent")?;
    if target.instance_id == "primary" && !edit.placement.is_identity() {
        return Err("the primary image is the fixed placement reference".into());
    }
    let unit_for = |id| -> Result<f64, String> {
        let xy = session
            .portable_layer_plane_unit(newvolim_scene::LayerId(id), 0, 1)
            .map_err(|e| e.to_string())?
            .ok_or("image XY axes need known matching physical units")?;
        let xz = session
            .portable_layer_plane_unit(newvolim_scene::LayerId(id), 0, 2)
            .map_err(|e| e.to_string())?
            .ok_or("image XZ axes need known matching physical units")?;
        let scale = physical_length_scale(&xy).ok_or("image physical unit is unsupported")?;
        if Some(scale) != physical_length_scale(&xz) {
            return Err("image axes use inconsistent physical units".into());
        }
        Ok(scale)
    };
    let scene_unit = unit_for(primary.layer_id)?;
    let input_unit = physical_length_scale(&edit.physical_unit)
        .ok_or("placement requires an explicit supported physical length unit")?;
    let p = edit.placement.validated()?;
    newvolim_scene::RigidPlacement::new(
        p.rotation_xyzw,
        p.translation_xyz.map(|v| v * (input_unit / scene_unit)),
    )
}

/// Validate every source and reconstruct the complete stack on a clone before one commit.
async fn restore_image_comparison(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(snapshot): Json<newvolim_protocol::ViewerSnapshot>,
) -> Result<Json<Vec<LayerChannelSummary>>, ApiError> {
    snapshot
        .validate()
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if snapshot.image_instances.is_empty() || snapshot.image_instances.len() > 4 {
        return Err((
            StatusCode::BAD_REQUEST,
            "comparison must contain one to four source instances".into(),
        ));
    }
    let primary = snapshot
        .image_instances
        .iter()
        .find(|i| i.instance_id == "primary")
        .ok_or((
            StatusCode::BAD_REQUEST,
            "comparison has no primary image".into(),
        ))?;
    if primary.dataset_id != dataset {
        return Err((
            StatusCode::BAD_REQUEST,
            "comparison primary dataset does not match".into(),
        ));
    }
    let root = state.resolve_dataset(&dataset)?;
    let mut sources = HashMap::new();
    for image in &snapshot.image_instances {
        let source = state.resolve_dataset(&image.dataset_id)?;
        let revision = state
            .sessions
            .revision_for(&image.dataset_id, &source)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        if revision != image.source_revision {
            return Err((
                StatusCode::CONFLICT,
                format!("source revision changed: {}", image.dataset_id),
            ));
        }
        sources.insert(image.dataset_id.clone(), source);
    }
    let sessions = state.sessions.clone();
    let layers = scoped_blocking(move || -> Result<Vec<LayerChannelSummary>, String> {
        let session_key = sessions.stable_session_key(&root)?;
        let mut prepared = sessions.session_for(&dataset, &root)?;
        for image in prepared
            .layer_channels()
            .into_iter()
            .filter(|l| l.layer_id != 0)
        {
            prepared
                .remove_image_layer(newvolim_scene::LayerId(image.layer_id))
                .map_err(|e| e.to_string())?;
        }
        for image in &snapshot.image_instances {
            let id = if image.instance_id == "primary" {
                newvolim_scene::LayerId(0)
            } else {
                let source_root = &sources[&image.dataset_id];
                let stable_source = dataset_identity::stable_dataset_id(source_root)?.0;
                let publication = sessions
                    .dataset_versions
                    .version(&stable_source)?
                    .try_into()
                    .map_err(|message: &'static str| message.to_owned())?;
                prepared
                    .add_portable_image_layer_instance_with_publication(
                        source_root,
                        stable_source,
                        publication,
                        image.source_revision.clone(),
                        image.instance_id.clone(),
                    )
                    .map_err(|e| e.to_string())?
            };
            let source = prepared
                .layer_channels()
                .into_iter()
                .find(|l| l.layer_id == id.0)
                .ok_or("restored source is absent")?;
            let pose = image.placement_for_source_origin(source.source_transform.translation)?;
            if id.0 == 0 && pose.rotation_xyzw != [0., 0., 0., 1.] {
                return Err("primary reference rotation is unsupported".into());
            }
            prepared
                .set_image_layer_placement(id, pose)
                .map_err(|e| e.to_string())?;
            prepared
                .set_layer_visible(id, image.visible)
                .map_err(|e| e.to_string())?;
        }
        for (target, image) in snapshot.image_instances.iter().enumerate() {
            let mut attempts = 0;
            loop {
                attempts += 1;
                if attempts > 16 {
                    return Err("could not restore image composite order".into());
                }
                let layers = prepared.layer_channels();
                let current = layers
                    .iter()
                    .position(|l| l.instance_id == image.instance_id)
                    .ok_or("restored instance is absent")?;
                if current == target {
                    break;
                }
                prepared
                    .move_image_layer(
                        newvolim_scene::LayerId(layers[current].layer_id),
                        if current > target { -1 } else { 1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        movie_job::apply_scene(&mut prepared, &snapshot.scene)?;
        // Source visibility is canonical in the saved instance list, rather than inferred by position.
        for image in &snapshot.image_instances {
            let id = prepared
                .layer_channels()
                .into_iter()
                .find(|l| l.instance_id == image.instance_id)
                .ok_or("restored image missing")?
                .layer_id;
            prepared
                .set_layer_visible(newvolim_scene::LayerId(id), image.visible)
                .map_err(|e| e.to_string())?;
        }
        let result = prepared.layer_channels();
        sessions
            .sessions
            .lock()
            .map_err(|_| "session store lock failed")?
            .insert(session_key, prepared);
        Ok(result)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(Json(layers))
}

async fn set_dataset_layer_placement(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(edit): Json<newvolim_protocol::ImageInstancePlacementEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let snapshot = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let target = snapshot
        .layer_channels()
        .into_iter()
        .find(|l| l.layer_id == layer)
        .ok_or((StatusCode::NOT_FOUND, "image instance is absent".into()))?;
    let source = state.resolve_dataset(&target.dataset_id)?;
    let revision = state
        .sessions
        .revision_for(&target.dataset_id, &source)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if revision != edit.source_revision || revision != target.source_revision {
        return Err((
            StatusCode::CONFLICT,
            "image source revision changed; refresh before applying a pose".into(),
        ));
    }
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_layer_placement(&dataset, &root, layer, edit))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "placement task failed".into(),
            )
        })?
        .map_err(|e| (StatusCode::BAD_REQUEST, e))
        .map(Json)
}

/// Apply the identity-keyed state of the complete image stack as one validated transaction.
async fn set_dataset_image_display_state(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(display): Json<ImageInstanceDisplayStateRequest>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_image_display_state(&dataset, &root, display))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
        .map(Json)
}

/// Replace one channel's transfer state; every later frame of the dataset renders it.
async fn set_dataset_channel(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(edit): Json<ChannelEdit>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    apply_channel_edit(&state, dataset, edit).await.map(Json)
}

async fn apply_channel_edit(
    state: &AppState,
    dataset: String,
    edit: ChannelEdit,
) -> Result<Vec<LayerChannelSummary>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || {
        sessions.set_channel_state(&dataset, &root, edit.layer_id, edit.channel, edit.state)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "session task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// Show or hide one image layer; every later frame of the dataset follows. With every image
/// layer hidden, 3D frames are empty frames with the overlays and 2D slices are blank.
async fn set_dataset_layer_visibility(
    State(state): State<AppState>,
    AxumPath((dataset, layer)): AxumPath<(String, u64)>,
    Json(body): Json<LayerVisibility>,
) -> Result<Json<Vec<LayerChannelSummary>>, (StatusCode, String)> {
    apply_layer_visibility(&state, dataset, layer, body.visible)
        .await
        .map(Json)
}

async fn apply_layer_visibility(
    state: &AppState,
    dataset: String,
    layer_id: u64,
    visible: bool,
) -> Result<Vec<LayerChannelSummary>, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    scoped_blocking(move || sessions.set_layer_visible(&dataset, &root, layer_id, visible))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "session task failed".to_owned(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ObjectMarkersQuery {
    #[serde(rename = "render", default)]
    _render: Option<String>,
    /// JSON array of `ObjectOverlayRequest`.
    overlays: String,
    /// JSON array of selected label masks to surface in 3D.
    #[serde(default)]
    labels: Option<String>,
    #[serde(default)]
    budget: Option<usize>,
    /// Client cache generation; not interpreted.
    #[serde(default)]
    v: Option<u64>,
}

/// Upper bound on markers one request may ask for.
const MAX_3D_OBJECT_BUDGET: usize = 2_000_000;

/// The 3D detection markers of the requested overlays as a binary `MarkerSet`
/// (`newvolim_residency::points`): Palace-local physical positions, radii and colours,
/// deterministically decimated to `budget`. The browser splats them itself after its volume
/// pass; server frames do the same internally.

/// Keep source feature arrays/objects native. Only transient display geometry is transformed.
fn placed_instance_overlays(
    session: &LocalSession,
    features: &FeatureStore,
    roots: &HashMap<String, PathBuf>,
    requests: &[newvolim_protocol::ImageInstanceOverlays],
) -> Result<MarkerSet, String> {
    if requests.len() > 4 {
        return Err("at most four image overlay recipes per frame".into());
    }
    if requests.iter().map(|r| r.labels.len()).sum::<usize>() > 4 {
        return Err("at most four categorical label previews per comparison".into());
    }
    let layers = session.layer_channels();
    let reference = layers
        .iter()
        .find(|l| l.layer_id == 0)
        .ok_or("reference image is absent")?;
    let mut display = MarkerSet::default();
    for request in requests {
        let image = layers
            .iter()
            .find(|l| l.instance_id == request.instance_id)
            .ok_or("overlay image instance is absent")?;
        if image.source_revision != request.source_revision {
            return Err("overlay source revision changed".into());
        }
        if !image.visible {
            continue;
        }
        if request.objects.len() > 16 || request.labels.len() > 4 {
            return Err("image overlay recipe exceeds the display budget".into());
        }
        let image_root = PathBuf::from(&image.source_path);
        let root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        let native = features.scene_markers(
            root,
            &request.objects,
            &request.labels,
            image.source_transform.scale,
            newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET / requests.len().max(1),
        )?;
        let shift = |t| newvolim_protocol::RigidPlacement::new([0., 0., 0., 1.], t);
        let placement = shift(image.source_transform.translation)?
            .then(request.placement)?
            .then(shift(reference.source_transform.translation.map(|x| -x))?)?;
        let placed = native.placed_by(placement)?;
        display.layers.extend(placed.layers);
        display.points.extend(placed.points);
        display.segments.extend(placed.segments);
        display.masks.extend(placed.masks);
    }
    Ok(display)
}
async fn dataset_instance_overlays(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Json(requests): Json<Vec<newvolim_protocol::ImageInstanceOverlays>>,
) -> Result<impl IntoResponse, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let roots = state.catalog_snapshot()?.overlays.clone();
    let features = state.features.clone();
    let bytes = scoped_blocking(move || {
        placed_instance_overlays(&session, &features, &roots, &requests).map(|m| m.encode())
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    ))
}

async fn dataset_object_markers(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<ObjectMarkersQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let requests: Vec<ObjectOverlayRequest> =
        serde_json::from_str(&query.overlays).map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid object overlays: {error}"),
            )
        })?;
    let labels: Vec<SelectedLabel3dRequest> = query
        .labels
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid selected label overlays: {error}"),
            )
        })?
        .unwrap_or_default();
    let budget = query
        .budget
        .unwrap_or(newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET)
        .min(MAX_3D_OBJECT_BUDGET);
    let _ = query.v;
    let root = state.resolve_dataset(&dataset)?;
    let feature_root = state.resolve_features(&dataset)?;
    let sessions = state.sessions.clone();
    let features = state.features.clone();
    let started = Instant::now();
    let bytes = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let spacing = session
            .portable_level_spacings()
            .map_err(|error| error.to_string())?
            .into_iter()
            .next()
            .ok_or("object markers need level-zero spacing")?;
        features
            .scene_markers(
                &feature_root,
                &requests,
                &labels,
                spacing.map(f64::from),
                budget,
            )
            .map(|set| set.encode())
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object marker task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let timing = HeaderValue::try_from(format!(
        "markers;dur={:.3}",
        started.elapsed().as_secs_f64() * 1_000.0
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode marker timing header".to_owned(),
        )
    })?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::HeaderName::from_static("server-timing"), timing),
        ],
        bytes,
    ))
}

async fn health() -> Json<newvolim_protocol::HealthResponse> {
    Json(newvolim_protocol::HealthResponse {
        status: "ok".into(),
    })
}

/// The access gate: every routed request is checked against the whitelist in
/// [`access_policy`] before its handler runs. Unlisted operations are refused, read-only
/// accounts are refused operations that change data or run jobs, and audited operations are
/// logged with their actor first (a request whose audit record cannot be written is refused).
async fn auth_gate(
    State(auth): State<AuthStore>,
    matched: Option<MatchedPath>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let method = request.method().as_str().to_owned();
    let Some(operation) = matched
        .as_ref()
        .and_then(|matched| access_policy::lookup(&method, matched.as_str()))
    else {
        return (
            StatusCode::FORBIDDEN,
            format!(
                "{method} {} is not an operation in the access policy",
                request.uri().path()
            ),
        )
            .into_response();
    };
    if operation.access == AccessClass::Public {
        return next.run(request).await;
    }
    let principal = match auth.principal(request.headers()) {
        Ok(Some(principal)) => principal,
        Ok(None) => return (StatusCode::UNAUTHORIZED, "login required").into_response(),
        Err(message) => return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    };
    if !matches!(method.as_str(), "GET" | "HEAD") {
        match auth.verify_csrf(request.headers()) {
            Ok(true) => {}
            Ok(false) => {
                return (StatusCode::FORBIDDEN, "missing or invalid CSRF token").into_response();
            }
            Err(message) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
            }
        }
    }
    if !operation.access.permits(principal.readonly) {
        return (
            StatusCode::FORBIDDEN,
            format!("read-only account: {} is not permitted", operation.name),
        )
            .into_response();
    }
    if operation.audited {
        if let Err(message) = auth.audit(
            &principal.username,
            &format!("op:{}", operation.name),
            request.uri().path(),
        ) {
            return (StatusCode::INTERNAL_SERVER_ERROR, message).into_response();
        }
    }
    request
        .extensions_mut()
        .insert(Identity(principal.username));
    next.run(request).await
}

/// `GET /v1/auth/policy`: the whole access policy, and which operations this account may use.
async fn auth_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<OperationPolicy>>, ApiError> {
    let readonly = state
        .auth
        .principal(&headers)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
        .is_some_and(|principal| principal.readonly);
    Ok(Json(
        access_policy::OPERATIONS
            .iter()
            .map(|operation| OperationPolicy {
                name: operation.name.to_owned(),
                method: operation.method.to_owned(),
                path: operation.path.to_owned(),
                access: operation.access,
                audited: operation.audited,
                allowed: operation.access.permits(readonly),
            })
            .collect(),
    ))
}

/// `GET /v1/models`: immutable model revisions available to this server.
async fn list_models(
    State(state): State<AppState>,
) -> Result<Json<Vec<SegmentationModelRevision>>, ApiError> {
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn set_model_alias(
    State(state): State<AppState>,
    Json(request): Json<ModelAliasRequest>,
) -> Result<Json<Vec<SegmentationModelRevision>>, ApiError> {
    state
        .model_catalog
        .set_alias(&request.alias, &request.revision_id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn set_model_archived(
    State(state): State<AppState>,
    AxumPath((model_id, revision_id)): AxumPath<(String, String)>,
    Json(request): Json<ModelArchiveRequest>,
) -> Result<Json<Vec<SegmentationModelRevision>>, ApiError> {
    state
        .model_catalog
        .set_archived(&model_id, &revision_id, request.archived)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .model_catalog
        .list()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn get_model_preview_artifact(
    State(state): State<AppState>,
    AxumPath((model_id, revision_id, role)): AxumPath<(String, String, String)>,
) -> Result<Response, ApiError> {
    if !matches!(
        role.as_str(),
        "evaluationTargetPreview" | "evaluationParentPreview" | "evaluationCandidatePreview"
    ) {
        return Err((
            StatusCode::NOT_FOUND,
            "model preview artifact not found".into(),
        ));
    }
    let (media_type, bytes) = state
        .model_catalog
        .artifact(&model_id, &revision_id, &role)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "model preview artifact not found".into(),
            )
        })?;
    let content_type = HeaderValue::from_str(&media_type).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "invalid artifact media type".into(),
        )
    })?;
    Ok(([(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

async fn get_annotation_snapshot(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<AnnotationSnapshot>, ApiError> {
    state
        .annotation_snapshots
        .get(&id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn list_movies(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<MovieProjectSummary>>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .list(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn list_bookmarks(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<newvolim_protocol::BookmarkSummary>>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .list(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn create_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::BookmarkCreate>,
) -> Result<(StatusCode, Json<newvolim_protocol::Bookmark>), ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let revision = state.sessions.revision_for(&dataset, &root).ok();
    state
        .views
        .create(&identity.0, &dataset, revision, request)
        .map(|value| (StatusCode::CREATED, Json(value)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn get_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<newvolim_protocol::Bookmark>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .get(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn update_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::BookmarkUpdate>,
) -> Result<Json<newvolim_protocol::Bookmark>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .update(&identity.0, &dataset, &id, request)
        .map(Json)
        .map_err(|message| {
            (
                if message.starts_with("bookmark revision changed") {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            )
        })
}

async fn delete_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn share_bookmark(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<(StatusCode, Json<newvolim_protocol::ShareLink>), ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .share_bookmark(&identity.0, &dataset, &id)
        .map(|value| (StatusCode::CREATED, Json(value)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn share_current_view(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<newvolim_protocol::ShareCurrentView>,
) -> Result<(StatusCode, Json<newvolim_protocol::ShareLink>), ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let revision = state.sessions.revision_for(&dataset, &root).ok();
    state
        .views
        .share_current(&identity.0, &dataset, revision, request)
        .map(|value| (StatusCode::CREATED, Json(value)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn list_shared_views(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<newvolim_protocol::SharedViewSummary>>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .views
        .list_shares(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn get_shared_view(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
) -> Result<Json<newvolim_protocol::SharedView>, ApiError> {
    let value = state
        .views
        .shared(&token)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    state.resolve_dataset(&value.dataset_id)?;
    Ok(Json(value))
}

async fn revoke_shared_view(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(token): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    state
        .views
        .revoke(&identity.0, &token)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    Ok(StatusCode::NO_CONTENT)
}

fn require_movie_placement_support(state: &AppState, dataset: &str) -> Result<(), ApiError> {
    let root = state.resolve_dataset(dataset)?;
    let session = state
        .sessions
        .session_for(dataset, &root)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if newvolim_portable::comparison_slice::needs_common_frame(&session) {
        return Err((StatusCode::BAD_REQUEST,"Movie scenes cannot capture multi-image rigid placements yet; save/share a comparison view".into()));
    }
    Ok(())
}

async fn create_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(mut request): Json<MovieProjectCreate>,
) -> Result<(StatusCode, Json<MovieProject>), ApiError> {
    require_movie_placement_support(&state, &dataset)?;
    let root = state.resolve_dataset(&dataset)?;
    let dataset_revision = state
        .sessions
        .revision_for(&dataset, &root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    hydrate_movie_scene_revisions(&state, &dataset, &mut request.initial_scene)?;
    let movie = state
        .movies
        .create(&identity.0, &dataset, dataset_revision, request)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(
            &identity.0,
            "movie.create",
            &format!("{dataset}/{}", movie.id),
        )
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::CREATED, Json(movie)))
}

async fn get_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<MovieProject>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .get(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn movie_keyframe_thumbnail(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id, keyframe)): AxumPath<(String, String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let feature_root = state.resolve_features(&dataset)?;
    let project = state
        .movies
        .get(&identity.0, &dataset, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    let scene = project
        .scene_keyframes
        .iter()
        .find(|value| value.id == keyframe)
        .map(|value| value.scene.clone())
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "movie keyframe does not exist".into(),
            )
        })?;
    if let Some(png) = state
        .movies
        .thumbnail(&id, &keyframe, project.revision)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
    {
        return Ok((
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=31536000, immutable"),
                ),
            ],
            png,
        ));
    }
    let sources = scene
        .layers
        .iter()
        .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
        .filter_map(|layer| {
            layer.source_dataset.as_deref().map(|source| {
                state.resolve_dataset(source).map(|root| {
                    (
                        source.to_owned(),
                        root,
                        layer
                            .stable_key
                            .strip_prefix("image:")
                            .unwrap_or(&layer.stable_key)
                            .to_owned(),
                    )
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let annotations = state.annotations.clone();
    let sessions = state.sessions.clone();
    let annotation_roots = state.catalog_snapshot()?.overlays.clone();
    let features = state.features.clone();
    let dataset_for_worker = dataset.clone();
    let aspect = project.default_render.width as f64 / project.default_render.height.max(1) as f64;
    let width = 192_u32;
    let height = (f64::from(width) / aspect).round().clamp(64.0, 192.0) as u32;
    let png = scoped_blocking(move || -> Result<Vec<u8>, String> {
        let _render_slot = MOVIE_THUMBNAIL_RENDER_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .map_err(|_| "movie thumbnail render lock was poisoned")?;
        let (primary_id, primary, _) = sources
            .first()
            .cloned()
            .unwrap_or_else(|| (dataset_for_worker.clone(), root.clone(), "primary".into()));
        let mut session = sessions.session_for(&primary_id, &primary)?;
        for (source_id, source, instance_id) in sources.iter().skip(1) {
            let revision = sessions.revision_for(source_id, source)?;
            let stable_source = dataset_identity::stable_dataset_id(source)?.0;
            let publication = sessions
                .dataset_versions
                .version(&stable_source)?
                .try_into()
                .map_err(|message: &'static str| message.to_owned())?;
            session
                .add_portable_image_layer_instance_with_publication(
                    source,
                    stable_source,
                    publication,
                    revision,
                    instance_id.clone(),
                )
                .map_err(|error| error.to_string())?;
        }
        let prepared = PreparedSceneBuilder {
            sessions: &sessions,
            annotations: &annotations,
            annotation_roots: &annotation_roots,
            features: &features,
        }
        .prepare(
            Some(session),
            &feature_root,
            Some(&scene),
            &scene.object_overlays,
            &[],
            &[],
        )?;
        let session = prepared
            .session
            .ok_or("movie thumbnail has no image session")?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or("movie thumbnail input has no spatial shape")?;
        let focus_xyz = Some(std::array::from_fn(|axis| {
            (scene.camera.focus_xyz[axis] / shape[axis].max(1) as f64).clamp(0.0, 1.0) as f32
        }));
        let mut stage = RenderStageRelease::detached();
        render_volume_frame(
            Some(&session),
            &primary,
            FrameSize::new(width, height).map_err(|error| error.to_string())?,
            CameraControls {
                orbit_delta: [0; 2],
                zoom: scene.camera.zoom,
                focus_xyz,
                orientation: Some(scene.camera.orientation),
            },
            &prepared.markers,
            None,
            VolumeRenderIntent::Settled,
            false,
            VolumeImageCodec::Png,
            &mut stage,
        )
        .map(|value| value.png)
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("movie thumbnail task stopped: {error}"),
        )
    })?
    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state
        .movies
        .store_thumbnail(&id, &keyframe, project.revision, &png)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

async fn update_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(mut request): Json<MovieProjectUpdate>,
) -> Result<Json<MovieProject>, ApiError> {
    require_movie_placement_support(&state, &dataset)?;
    state.resolve_dataset(&dataset)?;
    for keyframe in &mut request.scene_keyframes {
        hydrate_movie_scene_revisions(&state, &dataset, &mut keyframe.scene)?;
    }
    let movie = state
        .movies
        .update(&identity.0, &dataset, &id, request)
        .map_err(|message| {
            let status = if message.starts_with("movie revision changed") {
                StatusCode::CONFLICT
            } else if message == "movie does not exist" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })?;
    state
        .auth
        .audit(&identity.0, "movie.update", &format!("{dataset}/{id}"))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(movie))
}

fn hydrate_movie_scene_revisions(
    state: &AppState,
    primary_dataset: &str,
    scene: &mut newvolim_protocol::SceneSnapshot,
) -> Result<(), ApiError> {
    let needs_annotations = scene
        .layers
        .iter()
        .any(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Annotation);
    let needs_features = scene.layers.iter().any(|layer| {
        matches!(
            layer.kind,
            newvolim_protocol::MovieLayerKind::Label
                | newvolim_protocol::MovieLayerKind::Object
                | newvolim_protocol::MovieLayerKind::Measurement
                | newvolim_protocol::MovieLayerKind::Tracking
        )
    });
    let feature_root = (needs_annotations || needs_features)
        .then(|| state.resolve_features(primary_dataset))
        .transpose()?;
    let annotation_revision = if needs_annotations {
        let root = feature_root.as_deref().expect("feature root was resolved");
        Some(
            movie_job::annotation_revision(
                &state
                    .annotations
                    .layers(primary_dataset, root)
                    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
            )
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        )
    } else {
        None
    };
    let feature_revision = if needs_features {
        Some(
            movie_job::feature_revision(
                &state.features,
                feature_root.as_deref().expect("feature root was resolved"),
            )
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        )
    } else {
        None
    };
    for layer in &mut scene.layers {
        match layer.kind {
            newvolim_protocol::MovieLayerKind::Image => {
                let dataset = layer
                    .source_dataset
                    .clone()
                    .unwrap_or_else(|| primary_dataset.to_owned());
                let root = state.resolve_dataset(&dataset)?;
                layer.source_dataset = Some(dataset.clone());
                layer.source_revision = Some(
                    state
                        .sessions
                        .revision_for(&dataset, &root)
                        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
                );
            }
            newvolim_protocol::MovieLayerKind::Annotation => {
                layer.source_revision = annotation_revision.clone();
            }
            _ => layer.source_revision = feature_revision.clone(),
        }
    }
    Ok(())
}

async fn delete_movie(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .movies
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    state
        .auth
        .audit(&identity.0, "movie.delete", &format!("{dataset}/{id}"))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_annotation_snapshots(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<AnnotationSnapshotSummary>>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .annotation_snapshots
        .list(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn create_annotation_snapshot(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<AnnotationSnapshotCreate>,
) -> Result<(StatusCode, Json<AnnotationSnapshot>), ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let dataset_revision_id = state
        .sessions
        .revision_for(&dataset, &root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let areas = state
        .sam_masks
        .list_work_areas(&identity.0, &dataset)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let snapshots = state.annotation_snapshots.clone();
    let masks = state.sam_masks.clone();
    let actor = identity.0.clone();
    let snapshot_dataset = dataset.clone();
    let snapshot = scoped_blocking(move || {
        let mut session = session;
        snapshots.create(
            &actor,
            &snapshot_dataset,
            dataset_revision_id,
            request,
            &areas,
            &masks,
            |area, mask| snapshot_image_digest(&mut session, area, mask),
        )
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("annotation snapshot creation stopped: {error}"),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(
            &identity.0,
            "annotation_snapshot.create",
            &format!("{dataset}/{}", snapshot.snapshot_id),
        )
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::CREATED, Json(snapshot)))
}

fn snapshot_image_digest(
    session: &mut LocalSession,
    area: &SamWorkArea,
    mask: &SamRleMask,
) -> Result<String, String> {
    apply_sam_image_recipe(session, &area.image_recipe)?;
    let crop = portable_plane_crop_rgba(
        session,
        area.plane.axes().2,
        area.z,
        [
            mask.origin_xy[0],
            mask.origin_xy[1],
            mask.origin_xy[0] + mask.extent_xy[0],
            mask.origin_xy[1] + mask.extent_xy[1],
        ],
        1024,
    )?;
    let rgb = rgba_over_black_rgb(&crop.rgba);
    let mut digest = Sha256::new();
    digest.update(b"rozt.training-rgb-crop/v1\0");
    digest.update(crop.width.to_le_bytes());
    digest.update(crop.height.to_le_bytes());
    digest.update(crop.z.to_le_bytes());
    for value in crop.origin_xy.into_iter().chain(crop.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    digest.update(rgb);
    Ok(format!("{:x}", digest.finalize()))
}

fn zarr_metadata_revision(root: &Path) -> Result<String, String> {
    fn collect(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        // A Zarr array is a leaf in the node hierarchy. Its subdirectories are chunk keys
        // (for example `c/0/1/2` in Zarr v3), so descending into them can turn a metadata
        // revision into a walk over every chunk in a large image.
        let v3_metadata = directory.join("zarr.json");
        if v3_metadata.is_file() {
            let bytes = std::fs::read(&v3_metadata).map_err(|error| error.to_string())?;
            let is_array = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|json| {
                    json.get("node_type")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .as_deref()
                == Some("array");
            files.push(v3_metadata.clone());
            if is_array {
                return Ok(());
            }
        }
        let v2_array = directory.join(".zarray");
        if v2_array.is_file() {
            files.push(v2_array);
            let attributes = directory.join(".zattrs");
            if attributes.is_file() {
                files.push(attributes);
            }
            return Ok(());
        }
        for entry in std::fs::read_dir(directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
            if entry
                .file_type()
                .map_err(|error| error.to_string())?
                .is_dir()
            {
                if relative.components().next().is_some_and(|part| {
                    matches!(
                        part.as_os_str().to_str(),
                        Some("labels" | "tables" | "annotations")
                    )
                }) {
                    continue;
                }
                collect(root, &path, files)?;
            } else if path != v3_metadata
                && path != v2_array
                && matches!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("zarr.json" | ".zarray" | ".zattrs" | ".zgroup")
                )
            {
                files.push(path);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(root, root, &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err("dataset contains no Zarr metadata to identify".into());
    }
    let mut digest = Sha256::new();
    digest.update(b"rozt.zarr-metadata-revision/v1\0");
    for path in files {
        let relative = path.strip_prefix(root).map_err(|error| error.to_string())?;
        let mut bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("zarr.json" | ".zattrs")
        ) {
            if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let attributes =
                    if path.file_name().and_then(|name| name.to_str()) == Some("zarr.json") {
                        json.get_mut("attributes")
                    } else {
                        Some(&mut json)
                    };
                if let Some(attributes) = attributes.and_then(serde_json::Value::as_object_mut) {
                    attributes.remove(blockflow::image_metadata::ATTRIBUTE_KEY);
                    bytes = serde_json::to_vec(&json).map_err(|error| error.to_string())?;
                }
            }
        }
        digest.update((relative.as_os_str().len() as u64).to_le_bytes());
        digest.update(relative.as_os_str().as_encoded_bytes());
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    Ok(format!("zarr-metadata-sha256:{:x}", digest.finalize()))
}

fn object_table_revision(root: &Path, table_id: &str) -> Result<String, String> {
    let metadata = std::fs::read(root.join("tables").join(table_id).join("zarr.json"))
        .map_err(|error| format!("read object table metadata: {error}"))?;
    let mut digest = Sha256::new();
    digest.update(b"rozt-object-table-revision/v1\0");
    digest.update(&metadata);
    Ok(format!("{:x}", digest.finalize()))
}

/// `POST /v1/auth/guest`: sign in as the passwordless guest, when the server enables it.
async fn auth_guest_login(
    State(state): State<AppState>,
) -> Result<(HeaderMap, Json<AuthSession>), ApiError> {
    let (session, cookies) = state
        .auth
        .login_guest()
        .map_err(|message| (StatusCode::UNAUTHORIZED, message))?;
    session_response(session, cookies)
}

fn session_response(
    session: AuthSession,
    cookies: Vec<String>,
) -> Result<(HeaderMap, Json<AuthSession>), ApiError> {
    let mut headers = HeaderMap::new();
    for cookie in cookies {
        headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid session cookie: {error}"),
                )
            })?,
        );
    }
    Ok((headers, Json(session)))
}

async fn auth_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AuthSession>, ApiError> {
    state
        .auth
        .session(&headers)
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn auth_login(
    State(state): State<AppState>,
    Json(request): Json<LoginRequest>,
) -> Result<(HeaderMap, Json<AuthSession>), ApiError> {
    let (session, cookies) = state
        .auth
        .login(&request.username, &request.password)
        .map_err(|message| (StatusCode::UNAUTHORIZED, message))?;
    session_response(session, cookies)
}

async fn auth_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<(HeaderMap, Json<AuthSession>), ApiError> {
    let cookies = state
        .auth
        .logout(&headers)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let mut response_headers = HeaderMap::new();
    for cookie in cookies {
        response_headers.append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("invalid session cookie: {error}"),
                )
            })?,
        );
    }
    Ok((
        response_headers,
        Json(AuthSession {
            required: state.auth.required(),
            authenticated: !state.auth.required(),
            username: (!state.auth.required()).then(|| "anonymous".into()),
            readonly: false,
            guest_available: state
                .auth
                .guest_available()
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
            no_accounts: state
                .auth
                .no_accounts()
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        }),
    ))
}

async fn job_definitions(
    State(state): State<AppState>,
) -> Json<Vec<newvolim_protocol::JobDefinitionSummary>> {
    Json(state.jobs.definitions())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobDefinitionV2 {
    #[serde(flatten)]
    summary: newvolim_protocol::JobDefinitionSummary,
    input_contract: JobInputContract,
    output_contract: JobOutputContract,
}

fn job_contracts(definition_id: &str) -> (JobInputContract, JobOutputContract, JobBatchMode) {
    job_store::definition_contracts(definition_id).unwrap_or_else(|_| {
        job_store::definition_contracts(BuiltinJobDefinition::InspectDataset.id())
            .expect("built-in inspect contract")
    })
}

async fn job_definitions_v2(State(state): State<AppState>) -> Json<Vec<JobDefinitionV2>> {
    Json(
        state
            .jobs
            .definitions()
            .into_iter()
            .map(|summary| {
                let (input_contract, output_contract, _) = job_contracts(&summary.id);
                JobDefinitionV2 {
                    summary,
                    input_contract,
                    output_contract,
                }
            })
            .collect(),
    )
}

fn compatibility_for(
    state: &AppState,
    request: &JobCompatibilityRequest,
) -> JobCompatibilityResult {
    let definitions = state.jobs.definitions();
    let definition = definitions
        .iter()
        .find(|definition| definition.id == request.definition_id.0);
    let (_, _, _) = definition
        .map(|definition| job_contracts(&definition.id))
        .unwrap_or_else(|| job_contracts("unknown"));
    let mut group_issues = Vec::new();
    if definition.is_none() {
        group_issues.push(CompatibilityIssue::IncompatibleGroup {
            message: "unknown job definition".into(),
        });
    } else if definition
        .is_some_and(|definition| definition.version != request.definition_version.0)
    {
        group_issues.push(CompatibilityIssue::IncompatibleGroup {
            message: "job definition version changed".into(),
        });
    }
    let (input_contract, _, _) = definition
        .map(|definition| job_contracts(&definition.id))
        .unwrap_or_else(|| job_contracts("unknown"));
    let selected = match &request.inputs {
        JobInputSelection::Datasets { datasets } => datasets.as_slice(),
        _ => &[],
    };
    match &input_contract {
        JobInputContract::Datasets { cardinality, .. } => {
            if !cardinality.count_range().contains(selected.len()) {
                group_issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: format!(
                        "{} selected dataset(s) do not satisfy this job's cardinality",
                        selected.len()
                    ),
                });
            }
        }
        JobInputContract::Uploads { .. }
            if !matches!(request.inputs, JobInputSelection::Uploads { .. }) =>
        {
            group_issues.push(CompatibilityIssue::IncompatibleGroup {
                message: "this job accepts uploads, not catalog datasets".into(),
            });
        }
        _ => {}
    }
    let entries = state.catalog_snapshot().ok();
    let current_versions = match state
        .sessions
        .dataset_versions
        .versions_for(selected.iter().map(|input| input.dataset_id.0.as_str()))
    {
        Ok(versions) => versions,
        Err(message) => {
            group_issues.push(CompatibilityIssue::IncompatibleGroup {
                message: format!("dataset versions are unavailable: {message}"),
            });
            BTreeMap::new()
        }
    };
    let datasets = selected
        .iter()
        .map(|selected| {
            let mut issues = Vec::new();
            let current_version = current_versions
                .get(&selected.dataset_id.0)
                .copied()
                .unwrap_or_default();
            let entry = entries.as_ref().and_then(|snapshot| {
                snapshot
                    .entries
                    .iter()
                    .find(|entry| entry.name == selected.dataset_id.0)
            });
            if entry.is_some_and(|entry| entry.overlay_of.is_some()) {
                issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: "overlay catalog entries are not job input datasets".into(),
                });
            }
            if state.resolve_dataset(&selected.dataset_id.0).is_err() {
                issues.push(CompatibilityIssue::IncompatibleGroup {
                    message: "dataset is no longer available".into(),
                });
            }
            if selected
                .expected_version
                .is_some_and(|expected| expected != current_version)
            {
                issues.push(CompatibilityIssue::VersionChanged {
                    expected: selected.expected_version.unwrap(),
                    current: current_version,
                });
            }
            DatasetCompatibility {
                dataset_id: selected.dataset_id.clone(),
                version: current_version,
                eligible: issues.is_empty(),
                issues,
                resolved: ResolvedDatasetBindings::default(),
            }
        })
        .collect::<Vec<_>>();
    JobCompatibilityResult {
        definition_id: request.definition_id.clone(),
        definition_version: request.definition_version,
        compatible: group_issues.is_empty() && datasets.iter().all(|dataset| dataset.eligible),
        datasets,
        group_issues,
    }
}

async fn job_definition_compatibility(
    State(state): State<AppState>,
    Json(request): Json<JobCompatibilityRequest>,
) -> Json<JobCompatibilityResult> {
    Json(compatibility_for(&state, &request))
}

async fn compatible_job_definitions(
    State(state): State<AppState>,
    Json(request): Json<CompatibleJobDefinitionsRequest>,
) -> Json<CompatibleJobDefinitions> {
    let selected_count = match &request.inputs {
        JobInputSelection::Datasets { datasets } => datasets.len(),
        JobInputSelection::Uploads { uploads } => uploads.len(),
        JobInputSelection::None => 0,
    };
    let definitions = state
        .jobs
        .definitions()
        .into_iter()
        .filter_map(|summary| {
            let (input, output, mode) = job_contracts(&summary.id);
            let catalog_advertised = !matches!(
                summary.id.as_str(),
                "dataset.inspect"
                    | "dataset.inspect-process"
                    | job_store::CONVERT_OMEZARR_DEFINITION
                    | job_store::MOVIE_RENDER_DEFINITION
                    | job_store::BUILD_COLLECTION_DEFINITION
                    | "model.train-sam-decoder"
                    | "model.train-sam2-decoder"
            );
            if !catalog_advertised {
                return None;
            }
            let compatibility = compatibility_for(
                &state,
                &JobCompatibilityRequest {
                    definition_id: JobDefinitionId(summary.id.clone()),
                    definition_version: JobDefinitionVersion(summary.version),
                    inputs: request.inputs.clone(),
                    payload: serde_json::Value::Null,
                },
            );
            let mut issues = compatibility.group_issues;
            issues.extend(
                compatibility
                    .datasets
                    .into_iter()
                    .flat_map(|dataset| dataset.issues),
            );
            Some(CompatibleJobDefinition {
                definition: JobDefinitionContractSummary {
                    id: JobDefinitionId(summary.id),
                    version: JobDefinitionVersion(summary.version),
                    name: summary.name,
                    description: summary.description,
                    input,
                    output,
                    catalog_advertised,
                },
                compatible: compatibility.compatible,
                issues,
                child_job_count: match mode {
                    JobBatchMode::MapEach | JobBatchMode::CoupledMap => {
                        selected_count.try_into().unwrap_or(u32::MAX)
                    }
                    JobBatchMode::Reduce | JobBatchMode::Single => 1,
                },
            })
        })
        .collect();
    Json(CompatibleJobDefinitions { definitions })
}

async fn create_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(mut request): Json<CreateJobLaunchDraftRequest>,
) -> Result<(StatusCode, Json<JobLaunchDraft>), ApiError> {
    pin_current_dataset_versions(&state, &mut request.inputs)?;
    let compatibility = compatibility_for(
        &state,
        &JobCompatibilityRequest {
            definition_id: request.definition_id.clone(),
            definition_version: request.definition_version,
            inputs: request.inputs.clone(),
            payload: request.payload.clone(),
        },
    );
    state
        .jobs
        .create_launch_draft(&identity.0, request, compatibility)
        .map(|draft| (StatusCode::CREATED, Json(draft)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// Zero is a client-side request to resolve the current publication generation. Persist and
/// submit only concrete versions so a draft cannot silently float to newer pixels.
fn pin_current_dataset_versions(
    state: &AppState,
    inputs: &mut JobInputSelection,
) -> Result<(), ApiError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Ok(());
    };
    for input in datasets.iter_mut() {
        input.dataset_id = state.resolve_dataset_record(&input.dataset_id)?.0;
    }
    let versions = state
        .sessions
        .dataset_versions
        .versions_for(datasets.iter().map(|input| input.dataset_id.0.as_str()))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    for input in datasets {
        if input.expected_version.is_none() {
            input.expected_version = Some(versions[&input.dataset_id.0]);
        }
    }
    Ok(())
}

async fn get_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobLaunchDraft>, ApiError> {
    state
        .jobs
        .launch_draft(&identity.0, &id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn patch_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
    Json(patch): Json<PatchJobLaunchDraftRequest>,
) -> Result<Json<JobLaunchDraft>, ApiError> {
    let current = state
        .jobs
        .launch_draft(&identity.0, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    let compatibility = compatibility_for(
        &state,
        &JobCompatibilityRequest {
            definition_id: current.definition_id.clone(),
            definition_version: current.definition_version,
            inputs: patch
                .inputs
                .clone()
                .unwrap_or_else(|| current.inputs.clone()),
            payload: patch
                .payload
                .clone()
                .unwrap_or_else(|| current.payload.clone()),
        },
    );
    state
        .jobs
        .patch_launch_draft(&identity.0, &id, patch, compatibility)
        .map(Json)
        .map_err(|message| (StatusCode::CONFLICT, message))
}

async fn delete_job_launch_draft(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    state
        .jobs
        .delete_launch_draft(&identity.0, &id)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

fn batch_output_target(
    placement: &RequestedOutputPlacement,
    dataset: &str,
    multiple: bool,
) -> Result<JobOutputTarget, ApiError> {
    match placement {
        RequestedOutputPlacement::DefinitionDefault => Ok(JobOutputTarget::InInputDataset {
            group_name: None,
            conflict_policy: newvolim_protocol::JobOutputConflictPolicy::Fail,
        }),
        RequestedOutputPlacement::InputDataset {
            namespace,
            conflict_policy,
        } => Ok(JobOutputTarget::InInputDataset {
            group_name: (!namespace.is_empty()).then(|| namespace.clone()),
            conflict_policy: *conflict_policy,
        }),
        RequestedOutputPlacement::ConfiguredRoot {
            root_id,
            relative_name_template,
            conflict_policy,
        } => {
            if multiple && !relative_name_template.contains("{dataset}") {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "per-dataset output templates must contain {dataset}".into(),
                ));
            }
            Ok(JobOutputTarget::SeparateDataset {
                configured_root_id: root_id.0.clone(),
                relative_name: relative_name_template.replace("{dataset}", dataset),
                conflict_policy: *conflict_policy,
            })
        }
    }
}

fn selected_batch_datasets(inputs: &JobInputSelection) -> Result<Vec<DatasetInputRef>, ApiError> {
    let JobInputSelection::Datasets { datasets } = inputs else {
        return Err((
            StatusCode::BAD_REQUEST,
            "this batch endpoint currently accepts catalog datasets".into(),
        ));
    };
    let mut datasets = datasets.clone();
    datasets.sort_by_key(|dataset| dataset.ordinal);
    if datasets
        .windows(2)
        .any(|pair| pair[0].ordinal == pair[1].ordinal)
    {
        return Err((StatusCode::BAD_REQUEST, "duplicate input ordinal".into()));
    }
    Ok(datasets)
}

fn batch_requests(
    state: &AppState,
    submission: &JobBatchSubmission,
) -> Result<(JobBatchMode, Vec<JobSubmission>), ApiError> {
    let definition = state
        .jobs
        .definitions()
        .into_iter()
        .find(|definition| definition.id == submission.definition_id.0)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "unknown job definition".into()))?;
    if definition.version != submission.definition_version.0 {
        return Err((
            StatusCode::CONFLICT,
            "job definition version changed".into(),
        ));
    }
    if submission.resources.profile_id != definition.profile.profile_id
        || submission
            .resources
            .maximum_memory_per_node
            .is_some_and(|memory| memory > definition.profile.maximum_memory_per_node)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "requested resources exceed the selected server profile".into(),
        ));
    }
    let compatibility = compatibility_for(
        state,
        &JobCompatibilityRequest {
            definition_id: submission.definition_id.clone(),
            definition_version: submission.definition_version,
            inputs: submission.inputs.clone(),
            payload: submission.payload.clone(),
        },
    );
    if !compatibility.compatible {
        return Err((
            StatusCode::CONFLICT,
            serde_json::to_string(&compatibility)
                .unwrap_or_else(|_| "inputs are incompatible".into()),
        ));
    }
    let datasets = selected_batch_datasets(&submission.inputs)?;
    if datasets
        .iter()
        .any(|dataset| dataset.expected_version.is_none())
    {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "batch admission did not pin a concrete dataset publication".into(),
        ));
    }
    let (_, _, mode) = job_contracts(&definition.id);
    let output_placement = submission.output.clone();
    let requests = match mode {
        JobBatchMode::MapEach => datasets
            .iter()
            .map(|dataset| {
                Ok(JobSubmission {
                    definition_id: definition.id.clone(),
                    input_dataset: dataset.dataset_id.clone(),
                    input_dataset_version: dataset.expected_version,
                    payload: submission.payload.clone(),
                    output: batch_output_target(
                        &output_placement,
                        &dataset.dataset_id.0,
                        datasets.len() > 1,
                    )?,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()?,
        JobBatchMode::Reduce if definition.id == BuiltinJobDefinition::RegisterMerge.id() => {
            let first = datasets.first().ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "registration needs a fixed dataset".into(),
                )
            })?;
            let mut payload = submission.payload.clone();
            let object = payload.as_object_mut().ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "registration payload must be an object".into(),
                )
            })?;
            object.insert(
                "movingDatasets".into(),
                serde_json::to_value(
                    datasets
                        .iter()
                        .skip(1)
                        .map(|dataset| dataset.dataset_id.0.clone())
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
            );
            vec![JobSubmission {
                definition_id: definition.id,
                input_dataset: first.dataset_id.clone(),
                input_dataset_version: first.expected_version,
                payload,
                output: batch_output_target(&output_placement, &first.dataset_id.0, false)?,
            }]
        }
        JobBatchMode::Reduce => {
            return Err((
                StatusCode::NOT_IMPLEMENTED,
                "this reduce job still requires its definition-specific V1 payload".into(),
            ));
        }
        JobBatchMode::CoupledMap | JobBatchMode::Single => {
            return Err((
                StatusCode::NOT_IMPLEMENTED,
                "batch mode is not implemented".into(),
            ));
        }
    };
    // Validate every dataset, payload and output location before the first child is admitted.
    for request in &requests {
        let root = state.resolve_dataset(&request.input_dataset)?;
        state
            .jobs
            .preflight_submission(request, &root)
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    }
    Ok((mode, requests))
}

async fn submit_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(mut submission): Json<JobBatchSubmission>,
) -> Result<(StatusCode, Json<JobBatchSubmissionResult>), ApiError> {
    pin_current_dataset_versions(&state, &mut submission.inputs)?;
    if submission.launch_draft_id.is_some() != submission.launch_draft_revision.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "launchDraftId and launchDraftRevision must be supplied together".into(),
        ));
    }
    if let (Some(id), Some(revision)) = (
        &submission.launch_draft_id,
        submission.launch_draft_revision,
    ) {
        let draft = state
            .jobs
            .launch_draft(&identity.0, &id.0)
            .map_err(|message| (StatusCode::NOT_FOUND, message))?;
        if draft.revision != revision
            || draft.definition_id != submission.definition_id
            || draft.definition_version != submission.definition_version
            || draft.inputs != submission.inputs
        {
            return Err((
                StatusCode::CONFLICT,
                "launch draft changed before submission".into(),
            ));
        }
    }
    let (mode, requests) = batch_requests(&state, &submission)?;
    let planned_children = requests
        .iter()
        .map(|request| {
            (
                uuid::Uuid::new_v4().to_string(),
                Some(request.input_dataset.0.clone()),
            )
        })
        .collect::<Vec<_>>();
    let planned_output_reservations = planned_children
        .iter()
        .zip(&requests)
        .map(|((job_id, _), request)| {
            Ok((
                job_id.clone(),
                request.clone(),
                state.resolve_dataset(&request.input_dataset)?,
            ))
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    state
        .jobs
        .reserve_batch_outputs(&planned_output_reservations)
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let planned_child_ids = planned_children
        .iter()
        .map(|child| child.0.clone())
        .collect::<Vec<_>>();
    let admission = match state.jobs.begin_batch_admission(
        &identity.0,
        &submission.definition_id.0,
        submission.definition_version.0,
        mode,
        planned_children.clone(),
    ) {
        Ok(admission) => admission,
        Err(message) => {
            state
                .jobs
                .release_batch_output_reservations(&planned_child_ids);
            return Err((StatusCode::INTERNAL_SERVER_ERROR, message));
        }
    };
    let mut children = Vec::with_capacity(requests.len());
    for (request, (reserved_job_id, _)) in requests.into_iter().zip(&planned_children) {
        let input = request.input_dataset.clone();
        let (_, Json(summary)) = match submit_job_impl(
            state.clone(),
            identity.clone(),
            request,
            true,
            Some(reserved_job_id.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                state.jobs.discard_deferred(
                    &children
                        .iter()
                        .map(|(id, _): &(String, Option<String>)| id.clone())
                        .collect::<Vec<_>>(),
                );
                state
                    .jobs
                    .release_batch_output_reservations(&planned_child_ids);
                let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
                return Err(error);
            }
        };
        children.push((summary.id, Some(input.0)));
    }
    let child_ids = children
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    debug_assert_eq!(
        children.iter().map(|child| &child.0).collect::<Vec<_>>(),
        planned_children
            .iter()
            .map(|child| &child.0)
            .collect::<Vec<_>>()
    );
    let result = match state
        .jobs
        .commit_batch_admission(&identity.0, &admission.batch_id.0)
    {
        Ok(result) => result,
        Err(message) => {
            state.jobs.discard_deferred(&child_ids);
            state
                .jobs
                .release_batch_output_reservations(&planned_child_ids);
            let _ = state.jobs.discard_batch(&identity.0, &admission.batch_id.0);
            return Err((StatusCode::INTERNAL_SERVER_ERROR, message));
        }
    };
    if let (Some(id), Some(revision)) =
        (submission.launch_draft_id, submission.launch_draft_revision)
    {
        if let Err(message) = state.jobs.mark_launch_draft_submitted(
            &identity.0,
            &id.0,
            revision,
            result.batch_id.clone(),
        ) {
            state.jobs.discard_deferred(&child_ids);
            let _ = state.jobs.discard_batch(&identity.0, &result.batch_id.0);
            return Err((StatusCode::CONFLICT, message));
        }
    }
    for id in &child_ids {
        state
            .jobs
            .launch_deferred(id)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    }
    Ok((StatusCode::ACCEPTED, Json(result)))
}

fn summarize_batch(state: &AppState, owner: &str, id: &str) -> Result<JobBatchSummary, ApiError> {
    state
        .jobs
        .batch_summary(owner, id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn job_batch_summary(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobBatchSummary>, ApiError> {
    summarize_batch(&state, &identity.0, &id).map(Json)
}

async fn cancel_job_batch(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobBatchSummary>, ApiError> {
    let batch = state
        .jobs
        .batch(&identity.0, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    for child in batch.jobs {
        if state
            .jobs
            .detail(&child.job_id.0)
            .is_ok_and(|detail| !detail.summary.state.terminal())
        {
            state
                .jobs
                .cancel(&child.job_id.0)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        }
    }
    summarize_batch(&state, &identity.0, &id).map(Json)
}

async fn job_output_roots(State(state): State<AppState>) -> Json<Vec<JobOutputRootSummary>> {
    Json(state.jobs.output_roots())
}

#[derive(Deserialize)]
struct UploadOffsetQuery {
    offset: u64,
}

async fn create_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<UploadCreateRequest>,
) -> Result<(StatusCode, Json<UploadSessionSummary>), ApiError> {
    state
        .uploads
        .create(&identity.0, request)
        .map(|upload| (StatusCode::CREATED, Json(upload)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn get_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<UploadSessionSummary>, ApiError> {
    state
        .uploads
        .status(&id, &identity.0)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn append_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((id, index)): AxumPath<(String, usize)>,
    Query(query): Query<UploadOffsetQuery>,
    bytes: Bytes,
) -> Result<Json<UploadSessionSummary>, ApiError> {
    state
        .uploads
        .append(&id, &identity.0, index, query.offset, &bytes)
        .map(Json)
        .map_err(|message| (StatusCode::CONFLICT, message))
}

async fn complete_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<UploadSessionSummary>, ApiError> {
    state
        .uploads
        .complete(&id, &identity.0)
        .map(Json)
        .map_err(|message| (StatusCode::CONFLICT, message))
}

async fn delete_upload(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    state
        .uploads
        .remove(&id, &identity.0)
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn list_jobs(State(state): State<AppState>) -> Result<Json<Vec<JobSummary>>, ApiError> {
    state
        .jobs
        .list()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn job_projection(
    State(state): State<AppState>,
) -> Result<Json<newvolim_protocol::JobProjectionEvent>, ApiError> {
    state
        .jobs
        .job_projection()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn job_projection_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| serve_job_projection_notifications(socket, state.jobs))
}

async fn serve_job_projection_notifications(mut socket: WebSocket, jobs: JobStore) {
    let mut changes = jobs.subscribe_projection();
    let Ok(initial) = jobs.job_projection() else {
        return;
    };
    if socket
        .send(Message::Text(
            serde_json::to_string(&initial).unwrap().into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => None,
            },
            event = changes.recv() => match event {
                Ok(event) => Some(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => jobs.job_projection().ok(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        };
        let Some(event) = event else { continue };
        if socket
            .send(Message::Text(serde_json::to_string(&event).unwrap().into()))
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn job_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    upgrade.on_upgrade(move |socket| serve_job_notifications(socket, state.jobs))
}

async fn serve_job_notifications(mut socket: WebSocket, jobs: JobStore) {
    let mut changes = jobs.subscribe();
    let mut progress_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    let initial = serde_json::to_string(&JobNotification {
        revision: jobs.notification_revision(),
        reason: JobNotificationReason::Connected,
    })
    .unwrap();
    if socket.send(Message::Text(initial.into())).await.is_err() {
        return;
    }
    loop {
        let notification = tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => None,
            },
            revision = changes.recv() => match revision {
                Ok(revision) => Some((revision, JobNotificationReason::Lifecycle)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    Some((jobs.notification_revision(), JobNotificationReason::Resync))
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            _ = progress_tick.tick() => jobs.has_active_jobs().then(|| {
                (jobs.notification_revision(), JobNotificationReason::Progress)
            }),
        };
        let Some((revision, reason)) = notification else {
            continue;
        };
        let event = serde_json::to_string(&JobNotification { revision, reason }).unwrap();
        if socket.send(Message::Text(event.into())).await.is_err() {
            break;
        }
    }
}

async fn submit_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    Json(request): Json<JobSubmission>,
) -> Result<(StatusCode, Json<JobSummary>), ApiError> {
    submit_job_impl(state, identity, request, false, None).await
}

async fn submit_job_impl(
    state: AppState,
    identity: Identity,
    mut request: JobSubmission,
    deferred: bool,
    reserved_job_id: Option<String>,
) -> Result<(StatusCode, Json<JobSummary>), ApiError> {
    if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        let mut payload: MovieRenderJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = state
            .movies
            .get(
                &identity.0,
                request.input_dataset.as_str(),
                &payload.project_id,
            )
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        if project.revision != payload.project_revision {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "movie revision changed: expected {}, current {}",
                    payload.project_revision, project.revision
                ),
            ));
        }
        payload.project = Some(project);
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize frozen movie payload: {error}"),
            )
        })?;
    }
    if matches!(
        request.definition_id.as_str(),
        "model.train-sam-decoder" | "model.train-sam2-decoder"
    ) {
        let mut payload: TrainSamDecoderJobPayload = serde_json::from_value(request.payload)
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid training payload: {error}"),
                )
            })?;
        let snapshot = state
            .annotation_snapshots
            .get(&payload.snapshot_id)
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        if snapshot.dataset != request.input_dataset.as_str() {
            return Err((
                StatusCode::BAD_REQUEST,
                "training snapshot belongs to another input dataset".into(),
            ));
        }
        let parent = state
            .model_catalog
            .get(&payload.base_model_revision_id)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "training parent model revision is not installed".into(),
                )
            })?;
        if !parent
            .training_scopes
            .contains(&ModelTrainingScope::MaskDecoder)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selected parent model cannot train its mask decoder".into(),
            ));
        }
        payload.base_model_family = Some(parent.family.clone());
        payload.base_runtime_id = Some(parent.runtime_id.clone());
        payload.snapshot = Some(snapshot);
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize training payload: {error}"),
            )
        })?;
    }
    if request.definition_id == job_store::BUILD_COLLECTION_DEFINITION {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err((
                StatusCode::BAD_REQUEST,
                "cross-dataset analysis requires a separate .rozt-analysis output".into(),
            ));
        }
        let mut payload: newvolim_protocol::BuildCollectionJobPayload =
            serde_json::from_value(request.payload).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid collection payload: {error}"),
                )
            })?;
        if payload
            .sources
            .first()
            .map(|source| source.dataset_id.0.as_str())
            != Some(request.input_dataset.as_str())
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "the first collection source must be the selected input dataset".into(),
            ));
        }
        for source in &mut payload.sources {
            let feature_root = state.resolve_features(&source.dataset_id.0)?;
            source.dataset_id = state.resolve_dataset_record(&source.dataset_id)?.0;
            let table_root = feature_root.join("tables").join(&source.table_id.0);
            let reader = ngff_object_table::TableReader::open(&table_root).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!(
                        "cannot open object table {}/{}: {error}",
                        source.dataset_id.0, source.table_id.0
                    ),
                )
            })?;
            let mut required = vec![
                source.identity_column.as_str(),
                source.x_column.as_str(),
                source.y_column.as_str(),
                source.z_column.as_str(),
            ];
            match &payload.embedding.computation {
                newvolim_protocol::CollectionEmbeddingComputation::ExistingColumns => {
                    required.push(payload.embedding.x_column.as_str());
                    required.push(payload.embedding.y_column.as_str());
                    required.extend(payload.embedding.z_column.as_deref());
                    required.extend(
                        payload
                            .embedding
                            .additional_columns
                            .iter()
                            .map(String::as_str),
                    );
                }
                computation => {
                    required.extend(computation.feature_columns().iter().map(String::as_str))
                }
            }
            required.extend(source.timepoint_column.as_deref());
            required.extend(source.radius_column.as_deref());
            required.extend(payload.measurement_columns.iter().map(String::as_str));
            required.extend(source.bounds_columns.iter().flat_map(|bounds| {
                [
                    bounds.min_x.as_str(),
                    bounds.min_y.as_str(),
                    bounds.min_z.as_str(),
                    bounds.max_x.as_str(),
                    bounds.max_y.as_str(),
                    bounds.max_z.as_str(),
                ]
            }));
            for column in required {
                if !reader
                    .spec()
                    .columns
                    .iter()
                    .any(|candidate| candidate.name == column)
                {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "object table {}/{} has no column {column:?}",
                            source.dataset_id.0, source.table_id.0
                        ),
                    ));
                }
            }
            if reader.spec().identity != source.identity_column {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "object table {}/{} identifies rows by {:?}, not {:?}",
                        source.dataset_id.0,
                        source.table_id.0,
                        reader.spec().identity,
                        source.identity_column
                    ),
                ));
            }
            source.resolved_revision = Some(
                object_table_revision(&feature_root, &source.table_id.0)
                    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
            );
            let image_root = state.resolve_dataset(&source.dataset_id.0)?;
            let image_group = resolved_image_group(&image_root)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
            let metadata = blockflow::image_metadata::read_image_metadata(&image_group)
                .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
            source.resolved_image_metadata_revision = Some(metadata.revision);
            source.resolved_image_metadata =
                protocol_metadata_document(metadata.document).properties;
        }
        // Capture one named recipe per source while the registry and image metadata are available.
        // This keeps channel meaning stable when a selected point switches between datasets with
        // different channel orders. Explicit recipes supplied by an API client take precedence.
        if payload.display_recipes.is_empty() && payload.dataset_display_recipes.is_empty() {
            let source_datasets = payload
                .sources
                .iter()
                .map(|source| source.dataset_id.clone())
                .collect::<std::collections::BTreeSet<_>>();
            for (index, dataset_id) in source_datasets.into_iter().enumerate() {
                let image_root = state.resolve_dataset(&dataset_id.0)?;
                let session = state
                    .sessions
                    .session_for(&dataset_id.0, &image_root)
                    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
                let channels = session
                    .layer_channels()
                    .into_iter()
                    .next()
                    .map(|layer| {
                        layer
                            .channels
                            .into_iter()
                            .map(|channel| newvolim_protocol::ChannelDisplayRecipe {
                                channel_id: Some(channel.source_index.to_string()),
                                channel_name: channel.label,
                                fallback_names: Vec::new(),
                                color: channel.color_srgb,
                                inverted: channel.inverted,
                                visible: channel.enabled,
                                window: Some([channel.window_start, channel.window_end]),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let recipe_id = newvolim_protocol::DisplayRecipeId(format!("source-{index}"));
                payload
                    .display_recipes
                    .push(newvolim_protocol::ImageDisplayRecipe {
                        id: recipe_id.clone(),
                        display_name: format!("{} collection view", dataset_id.0),
                        channels,
                        crop: newvolim_protocol::CropPolicy::default(),
                    });
                payload
                    .dataset_display_recipes
                    .push(newvolim_protocol::DatasetDisplayRecipe {
                        dataset_id,
                        recipe_id,
                    });
            }
        }
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize resolved collection payload: {error}"),
            )
        })?;
    }
    let conversion_upload = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err((
                StatusCode::BAD_REQUEST,
                "image conversion requires a separate OME-Zarr output".into(),
            ));
        }
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        if request.input_dataset
            != newvolim_protocol::DatasetId(format!("upload:{}", payload.upload_id))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "conversion input must identify its upload session".into(),
            ));
        }
        Some(
            state
                .uploads
                .completed_root(&payload.upload_id, &identity.0)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?,
        )
    } else {
        None
    };
    let conversion_input = conversion_upload.is_some();
    if !conversion_input {
        request.input_dataset = state.resolve_dataset_record(&request.input_dataset)?.0;
    }
    let root = match conversion_upload {
        Some(root) => root,
        None => state.resolve_dataset(&request.input_dataset)?,
    };
    if !conversion_input && request.input_dataset_version.is_none() {
        request.input_dataset_version = Some(
            state
                .sessions
                .dataset_versions
                .version(request.input_dataset.as_str())
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        );
    }
    let (additional_roots, additional_dataset_ids) = if request.definition_id
        == job_store::BUILD_COLLECTION_DEFINITION
    {
        let payload: newvolim_protocol::BuildCollectionJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid collection payload: {error}"),
                )
            })?;
        let dataset_ids = payload
            .sources
            .iter()
            .skip(1)
            .map(|source| source.dataset_id.0.clone())
            .collect::<Vec<_>>();
        let roots = payload
            .sources
            .iter()
            .skip(1)
            .map(|source| state.resolve_features(&source.dataset_id.0))
            .collect::<Result<Vec<_>, _>>()?;
        (roots, dataset_ids)
    } else if request.definition_id == BuiltinJobDefinition::RegisterMerge.id() {
        if !matches!(request.output, JobOutputTarget::SeparateDataset { .. }) {
            return Err((
                StatusCode::BAD_REQUEST,
                "register-and-merge requires a separate output dataset".into(),
            ));
        }
        let mut payload: newvolim_protocol::RegisterMergeJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid registration payload: {error}"),
                )
            })?;
        let moving_dataset_ids = payload
            .moving_datasets
            .iter()
            .map(|dataset| {
                state
                    .resolve_dataset_record(dataset)
                    .map(|record| record.0 .0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let roots = payload
            .moving_datasets
            .iter()
            .map(|dataset| state.resolve_dataset(dataset))
            .collect::<Result<Vec<_>, _>>()?;
        let mut datasets = vec![(request.input_dataset.0.clone(), root.clone())];
        datasets.extend(
            payload
                .moving_datasets
                .iter()
                .cloned()
                .zip(roots.iter().cloned()),
        );
        let mut indices = Vec::with_capacity(datasets.len());
        for (name, dataset_root) in datasets {
            let layers = state
                .sessions
                .session_for(&name, &dataset_root)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?
                .layer_channels();
            let matches = layers
                .first()
                .into_iter()
                .flat_map(|layer| &layer.channels)
                .filter(|channel| {
                    channel.label.as_deref() == Some(payload.registration_channel.as_str())
                })
                .map(|channel| channel.source_index)
                .collect::<Vec<_>>();
            match matches.as_slice() {
                [index] => indices.push(*index),
                [] => {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "dataset {name:?} has no channel named {:?}",
                            payload.registration_channel
                        ),
                    ));
                }
                _ => {
                    return Err((
                        StatusCode::BAD_REQUEST,
                        format!(
                            "dataset {name:?} has more than one channel named {:?}",
                            payload.registration_channel
                        ),
                    ));
                }
            }
        }
        if indices.windows(2).any(|pair| pair[0] != pair[1]) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "channel {:?} exists in every dataset but has different source positions; this registration engine currently requires a consistent channel order",
                    payload.registration_channel
                ),
            ));
        }
        payload.resolved_channel_indices = Some(indices);
        payload.moving_datasets = moving_dataset_ids.clone();
        request.payload = serde_json::to_value(payload).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialize registration payload: {error}"),
            )
        })?;
        (roots, moving_dataset_ids)
    } else if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        let payload: MovieRenderJobPayload = serde_json::from_value(request.payload.clone())
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = payload.project.ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "movie payload has no frozen project".to_owned(),
            )
        })?;
        let sources = project
            .scene_keyframes
            .first()
            .into_iter()
            .flat_map(|keyframe| &keyframe.scene.layers)
            .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
            .filter_map(|layer| layer.source_dataset.clone())
            .collect::<Vec<_>>();
        let canonical_sources = sources
            .iter()
            .map(|dataset| {
                state
                    .resolve_dataset_record(dataset)
                    .map(|record| record.0 .0)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if canonical_sources.first().map(String::as_str) != Some(request.input_dataset.as_str())
            || project.scene_keyframes.iter().any(|keyframe| {
                keyframe
                    .scene
                    .layers
                    .iter()
                    .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
                    .filter_map(|layer| layer.source_dataset.as_deref())
                    .ne(sources.iter().map(String::as_str))
            })
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "movie image layers changed between keyframes".into(),
            ));
        }
        let dataset_ids = canonical_sources.into_iter().skip(1).collect::<Vec<_>>();
        let roots = dataset_ids
            .iter()
            .map(|dataset| state.resolve_dataset(&dataset))
            .collect::<Result<Vec<_>, _>>()?;
        (roots, dataset_ids)
    } else {
        (Vec::new(), Vec::new())
    };
    let additional_versions = state
        .sessions
        .dataset_versions
        .versions_for(additional_dataset_ids.iter().map(String::as_str))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let additional_inputs = additional_dataset_ids
        .into_iter()
        .map(|dataset_id| {
            Ok(newvolim_protocol::PinnedDatasetInput {
                expected_version: additional_versions[&dataset_id].try_into().map_err(
                    |message: &'static str| (StatusCode::BAD_REQUEST, message.to_owned()),
                )?,
                dataset_id: newvolim_protocol::DatasetId(dataset_id),
                // JobStore binds the resolved immutable roots below before persistence.
                locator: newvolim_protocol::PinnedDatasetLocator::default(),
                source_revision: String::new(),
                access: newvolim_protocol::DatasetAccess::Read,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let feature_root = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        root.clone()
    } else {
        state.resolve_features(&request.input_dataset)?
    };
    let movie_annotations = if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        Some(
            state
                .annotations
                .layers(request.input_dataset.as_str(), &feature_root)
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        )
    } else {
        None
    };
    let actor = identity.0;
    let job = if deferred {
        match reserved_job_id {
            Some(id) => state.jobs.submit_deferred_for_batch(
                request,
                root,
                feature_root,
                additional_roots,
                additional_inputs,
                movie_annotations,
                actor.clone(),
                None,
                id,
            ),
            None => state.jobs.submit_deferred(
                request,
                root,
                feature_root,
                additional_roots,
                additional_inputs,
                movie_annotations,
                actor.clone(),
                None,
            ),
        }
    } else {
        state.jobs.submit(
            request,
            root,
            feature_root,
            additional_roots,
            additional_inputs,
            movie_annotations,
            actor.clone(),
            None,
        )
    }
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&actor, "job.submit", &job.id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

async fn job_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobDetail>, ApiError> {
    state
        .jobs
        .detail(&id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn job_progress(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Option<JobRunProgress>>, ApiError> {
    state
        .jobs
        .progress(&id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JobEventsQuery {
    #[serde(default)]
    since: u64,
    #[serde(default = "default_job_event_limit")]
    limit: usize,
}

const fn default_job_event_limit() -> usize {
    200
}

async fn job_events(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<JobEventsQuery>,
) -> Result<Json<JobEventPage>, ApiError> {
    state
        .jobs
        .events(&id, query.since, query.limit)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JobLogQuery {
    #[serde(default)]
    offset: u64,
    #[serde(default = "default_job_log_limit")]
    limit: usize,
}

const fn default_job_log_limit() -> usize {
    64 * 1024
}

async fn job_stdout(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<JobLogQuery>,
) -> Result<Json<JobLogSlice>, ApiError> {
    job_log(&state, &id, "stdout", query).map(Json)
}

async fn job_stderr(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<JobLogQuery>,
) -> Result<Json<JobLogSlice>, ApiError> {
    job_log(&state, &id, "stderr", query).map(Json)
}

fn job_log(
    state: &AppState,
    id: &str,
    stream: &str,
    query: JobLogQuery,
) -> Result<JobLogSlice, ApiError> {
    state
        .jobs
        .log(id, stream, query.offset, query.limit)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn job_artifact(
    State(state): State<AppState>,
    AxumPath((id, name)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    let path = state
        .jobs
        .artifact_path(&id, &name)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|error| (StatusCode::NOT_FOUND, error.to_string()))?;
    let length = file
        .metadata()
        .await
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .len();
    let content_type = if name.ends_with(".mp4") {
        "video/mp4"
    } else if name.ends_with(".webm") {
        "video/webm"
    } else if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else if name.ends_with(".json") {
        "application/json"
    } else {
        "application/octet-stream"
    };
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, length)
        .header(header::CONTENT_DISPOSITION, "attachment")
        .body(Body::from_stream(ReaderStream::new(file)))
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
}

async fn cancel_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .cancel(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.cancel", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

async fn pause_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .pause(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.pause", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

async fn resume_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .resume(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.resume", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

async fn approve_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .approve_review(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.review_approve", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

async fn reject_job_review(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .reject_review(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.review_reject", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

async fn job_label_preview(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobLabelPreviewSummary>, ApiError> {
    let (staging, input_dataset) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let levels = scoped_blocking(move || features.staged_label_levels(&staging))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "job label preview discovery task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let shape_xyz = levels.first().copied().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "job label preview has no arrays".into(),
        )
    })?;
    Ok(Json(JobLabelPreviewSummary {
        job_id: id,
        input_dataset: newvolim_protocol::DatasetId(input_dataset),
        shape_xyz,
        levels,
    }))
}

async fn job_label_preview_tile(
    State(state): State<AppState>,
    AxumPath((id, level, tile_x, tile_y)): AxumPath<(String, usize, u32, u32)>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let png = scoped_blocking(move || {
        features.staged_label_tile(
            &staging,
            level,
            tile_x,
            tile_y,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
            query.z,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job label preview tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    ))
}

async fn job_label_preview_plane_tile(
    State(state): State<AppState>,
    AxumPath((id, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        usize,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let (staging, _) = state
        .jobs
        .review_label_staging(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let features = state.features.clone();
    let png = scoped_blocking(move || {
        features.staged_label_plane_tile(
            &staging,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.outline,
            query.opacity,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job label preview plane tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        png,
    ))
}

async fn retry_job_cleanup(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<JobSummary>, ApiError> {
    let summary = state
        .jobs
        .retry_cleanup(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&identity.0, "job.retry_cleanup", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(summary))
}

async fn retry_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<JobSummary>), ApiError> {
    let (request, _, additional_inputs) = state
        .jobs
        .retry_request(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let conversion_root = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        let payload: newvolim_protocol::ConvertOmeZarrJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid conversion payload: {error}"),
                )
            })?;
        Some(
            state
                .uploads
                .completed_root(&payload.upload_id, &identity.0)
                .map_err(|message| (StatusCode::BAD_REQUEST, message))?,
        )
    } else {
        None
    };
    let root = match conversion_root {
        Some(root) => root,
        None => state.resolve_dataset(&request.input_dataset)?,
    };
    let feature_root = if request.definition_id == job_store::CONVERT_OMEZARR_DEFINITION {
        root.clone()
    } else {
        state.resolve_features(&request.input_dataset)?
    };
    let additional_roots = if request.definition_id == job_store::BUILD_COLLECTION_DEFINITION {
        additional_inputs
            .iter()
            .map(|input| state.resolve_features(&input.dataset_id.0))
            .collect::<Result<Vec<_>, _>>()?
    } else if request.definition_id == BuiltinJobDefinition::RegisterMerge.id() {
        let payload: newvolim_protocol::RegisterMergeJobPayload =
            serde_json::from_value(request.payload.clone()).map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid registration payload: {error}"),
                )
            })?;
        payload
            .moving_datasets
            .iter()
            .map(|dataset| state.resolve_dataset(dataset))
            .collect::<Result<Vec<_>, _>>()?
    } else if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        let payload: MovieRenderJobPayload = serde_json::from_value(request.payload.clone())
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("invalid movie payload: {error}"),
                )
            })?;
        let project = payload.project.ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "movie payload has no frozen project".to_owned(),
            )
        })?;
        project
            .scene_keyframes
            .first()
            .into_iter()
            .flat_map(|keyframe| &keyframe.scene.layers)
            .filter(|layer| layer.kind == newvolim_protocol::MovieLayerKind::Image)
            .filter_map(|layer| layer.source_dataset.as_deref())
            .skip(1)
            .map(|dataset| state.resolve_dataset(dataset))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    let movie_annotations = if request.definition_id == job_store::MOVIE_RENDER_DEFINITION {
        Some(
            state
                .annotations
                .layers(request.input_dataset.as_str(), &feature_root)
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?,
        )
    } else {
        None
    };
    let job = state
        .jobs
        .submit(
            request,
            root,
            feature_root,
            additional_roots,
            additional_inputs,
            movie_annotations,
            identity.0,
            Some(id),
        )
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .audit(&job.submitter, "job.retry", &job.id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

async fn clear_job(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let detail = state
        .jobs
        .detail(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .jobs
        .clear(&id)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .auth
        .record_job_tombstone(&detail, &identity.0)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state
        .auth
        .audit(&identity.0, "job.clear", &id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_completed_jobs(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
) -> Result<Json<Vec<String>>, ApiError> {
    let (cleared, retired_directories) = state
        .jobs
        .clear_completed()
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    if !retired_directories.is_empty() {
        tokio::task::spawn_blocking(move || {
            for directory in retired_directories {
                if let Err(error) = std::fs::remove_dir_all(&directory) {
                    eprintln!(
                        "warning: could not remove retired job directory {}: {error}",
                        directory.display()
                    );
                }
            }
        });
    }
    state
        .auth
        .record_job_tombstones(&cleared, &identity.0)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(
        cleared
            .into_iter()
            .map(|detail| detail.summary.id)
            .collect(),
    ))
}

async fn list_datasets(State(state): State<AppState>) -> Result<Json<DatasetList>, ApiError> {
    state.dataset_list().map(Json)
}

/// Publication boundary for writers outside ROZT. NGFF metadata cannot reveal an in-place chunk
/// replacement, so external tools call this after atomically publishing pixel content.
async fn invalidate_dataset(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<DatasetVersion>, ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let (_, version) = state
        .sessions
        .evict_dataset(&dataset, &root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    state
        .features
        .invalidate_roots(&HashSet::from([root]))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(version))
}

fn catalog_source_root(
    state: &AppState,
    source_id: &str,
    require_writable: bool,
) -> Result<PathBuf, ApiError> {
    let source = state
        .registry_config
        .sources
        .iter()
        .find(|source| source.id == source_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "unknown catalog source".into()))?;
    if require_writable && !source.writable {
        return Err((StatusCode::FORBIDDEN, "catalog source is read-only".into()));
    }
    let root = source.root.as_ref().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "this catalog source has no directory root".into(),
        )
    })?;
    root.canonicalize().map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("open catalog root: {error}"),
        )
    })
}

fn validate_catalog_components(components: &[String]) -> Result<(), ApiError> {
    if components.len() > 128 {
        return Err((StatusCode::BAD_REQUEST, "directory path is too deep".into()));
    }
    for component in components {
        if component.is_empty()
            || component.len() > 255
            || component == "."
            || component == ".."
            || component.contains('/')
            || component.contains('\\')
            || component.chars().any(char::is_control)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("invalid directory component {component:?}"),
            ));
        }
    }
    Ok(())
}

fn catalog_directory(root: &Path, components: &[String]) -> Result<PathBuf, ApiError> {
    validate_catalog_components(components)?;
    let joined = components
        .iter()
        .fold(root.to_owned(), |path, part| path.join(part));
    let canonical = joined.canonicalize().map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            format!("destination directory does not exist: {error}"),
        )
    })?;
    if !canonical.starts_with(root) || !canonical.is_dir() {
        return Err((
            StatusCode::BAD_REQUEST,
            "destination is outside the catalog root or is not a directory".into(),
        ));
    }
    if catalog_path_is_inside_zarr(root, &canonical) {
        return Err((
            StatusCode::BAD_REQUEST,
            "destination is inside an OME-Zarr dataset".into(),
        ));
    }
    Ok(canonical)
}

fn is_zarr_container(path: &Path) -> bool {
    let named_zarr = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".zarr"));
    named_zarr
        || path.join("zarr.json").is_file()
        || path.join(".zgroup").is_file()
        || path.join(".zarray").is_file()
        || path.join(".zmetadata").is_file()
}

fn catalog_path_is_inside_zarr(root: &Path, path: &Path) -> bool {
    let mut current = path;
    while current != root {
        if is_zarr_container(current) {
            return true;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent;
    }
    false
}

fn catalog_directories(root: &Path) -> Result<Vec<Vec<String>>, String> {
    let mut directories = Vec::new();
    catalog_directory_branch(root, root, 0, &mut directories)?;
    directories.sort();
    Ok(directories)
}

/// Return whether this branch is useful as catalog structure: it contains an OME-Zarr dataset or
/// an actually empty destination. Directories containing only unrelated files are deliberately not
/// offered by the move picker.
fn catalog_directory_branch(
    root: &Path,
    directory: &Path,
    depth: usize,
    directories: &mut Vec<Vec<String>>,
) -> Result<bool, String> {
    if depth > 128 {
        return Ok(false);
    }
    let children = match std::fs::read_dir(directory) {
        Ok(children) => children,
        Err(error) if directory == root => return Err(error.to_string()),
        Err(_) => return Ok(false),
    };
    let mut has_entry = false;
    let mut relevant_descendant = false;
    for child in children {
        let child = child.map_err(|error| error.to_string())?;
        has_entry = true;
        let kind = child.file_type().map_err(|error| error.to_string())?;
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let path = child.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_zarr_container(&path) {
            relevant_descendant = true;
            continue;
        }
        relevant_descendant |= catalog_directory_branch(root, &path, depth + 1, directories)?;
    }

    let relevant = !has_entry || relevant_descendant;
    if relevant && directory != root {
        let relative = directory
            .strip_prefix(root)
            .map_err(|error| error.to_string())?;
        directories.push(
            relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect(),
        );
        if directories.len() >= 100_000 {
            return Err("catalog contains more than 100,000 directories".into());
        }
    }
    Ok(relevant)
}

async fn list_catalog_directories(
    State(state): State<AppState>,
    AxumPath(source): AxumPath<String>,
) -> Result<Json<CatalogDirectoryList>, ApiError> {
    let root = catalog_source_root(&state, &source, false)?;
    let listed = scoped_blocking(move || catalog_directories(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "directory listing task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(CatalogDirectoryList {
        source_id: source,
        directories: listed,
    }))
}

async fn create_catalog_directory(
    State(state): State<AppState>,
    Json(request): Json<CatalogCreateDirectoryRequest>,
) -> Result<Json<CatalogDirectoryList>, ApiError> {
    validate_catalog_components(std::slice::from_ref(&request.name))?;
    let root = catalog_source_root(&state, &request.source_id, true)?;
    let parent = catalog_directory(&root, &request.parent)?;
    let target = parent.join(&request.name);
    let _gate = state.catalog_scan.gate.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog mutation gate failed".into(),
        )
    })?;
    if target.exists() {
        return Err((StatusCode::CONFLICT, "directory already exists".into()));
    }
    std::fs::create_dir(&target).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("create directory: {error}"),
        )
    })?;
    let directories = catalog_directories(&root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(CatalogDirectoryList {
        source_id: request.source_id,
        directories,
    }))
}

fn move_catalog_paths(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut completed = Vec::<(PathBuf, PathBuf)>::new();
    for (source, target) in pairs {
        if target.exists() {
            return Err(format!("destination already exists: {}", target.display()));
        }
        if let Err(error) = std::fs::rename(source, target) {
            let mut rollback_errors = Vec::new();
            for (moved_source, moved_target) in completed.iter().rev() {
                if let Err(rollback) = std::fs::rename(moved_target, moved_source) {
                    rollback_errors.push(rollback.to_string());
                }
            }
            return Err(if rollback_errors.is_empty() {
                format!("move {}: {error}", source.display())
            } else {
                format!(
                    "move {}: {error}; rollback also failed: {}",
                    source.display(),
                    rollback_errors.join("; ")
                )
            });
        }
        completed.push((source.clone(), target.clone()));
    }
    Ok(())
}

async fn move_catalog_datasets(
    State(state): State<AppState>,
    Json(request): Json<CatalogMoveDatasetsRequest>,
) -> Result<Json<DatasetList>, ApiError> {
    if request.datasets.is_empty() || request.datasets.len() > 10_000 {
        return Err((
            StatusCode::BAD_REQUEST,
            "select between one and 10,000 datasets".into(),
        ));
    }
    let root = catalog_source_root(&state, &request.source_id, true)?;
    let destination = catalog_directory(&root, &request.destination)?;
    let snapshot = state.catalog_snapshot()?;
    let entries = snapshot.entries.clone();
    let datasets = snapshot.datasets.clone();
    let mut sources = Vec::<PathBuf>::new();
    for name in &request.datasets {
        let entry = entries
            .iter()
            .find(|entry| &entry.name == name)
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("unknown dataset {name}")))?;
        if entry.source_id != request.source_id || entry.overlay_of.is_some() {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("dataset {name} is not a movable image in this source"),
            ));
        }
        let source = datasets
            .get(name)
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("dataset {name} is unavailable"),
                )
            })?
            .canonicalize()
            .map_err(|error| (StatusCode::BAD_REQUEST, format!("open {name}: {error}")))?;
        if source == root || !source.starts_with(&root) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("dataset {name} is not contained by its catalog root"),
            ));
        }
        let mut ancestor = source.parent();
        while let Some(path) = ancestor {
            if path == root {
                break;
            }
            if is_zarr_container(path) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("dataset {name} is an image group inside another Zarr container"),
                ));
            }
            ancestor = path.parent();
        }
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    for (index, left) in sources.iter().enumerate() {
        if sources
            .iter()
            .enumerate()
            .any(|(other, right)| index != other && right.starts_with(left))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selection contains nested dataset directories".into(),
            ));
        }
        if destination.starts_with(left) {
            return Err((
                StatusCode::BAD_REQUEST,
                "cannot move a dataset into itself".into(),
            ));
        }
    }
    let mut targets = HashSet::new();
    let mut pairs = Vec::new();
    for source in sources {
        let file_name = source.file_name().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "dataset has no directory name".into(),
            )
        })?;
        let target = destination.join(file_name);
        if target == source {
            return Err((
                StatusCode::CONFLICT,
                "dataset is already in that directory".into(),
            ));
        }
        if target.exists() || !targets.insert(target.clone()) {
            return Err((
                StatusCode::CONFLICT,
                format!(
                    "destination already contains {}",
                    file_name.to_string_lossy()
                ),
            ));
        }
        pairs.push((source, target));
    }
    let mutation_gate = state.catalog_scan.gate.clone();
    scoped_blocking(move || {
        let _gate = mutation_gate
            .lock()
            .map_err(|_| "catalog mutation gate failed".to_owned())?;
        move_catalog_paths(&pairs)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "dataset move task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    rescan_datasets_impl(state.clone(), true, false, CatalogScanMode::Publication).await?;
    state.dataset_list().map(Json)
}

async fn refresh_dataset_metadata_catalog(
    State(state): State<AppState>,
) -> Result<Json<DatasetList>, ApiError> {
    let worker_state = state.clone();
    scoped_blocking(move || {
        let _gate = worker_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        let current = worker_state.catalog_snapshot()?;
        let datasets = current.datasets.clone();
        let mut entries = current.entries.clone();
        hydrate_dataset_metadata(
            &mut entries,
            &datasets,
            &worker_state.registry_config.catalog_index,
            true,
        );
        let mut next = (*current).clone();
        next.entries = entries;
        worker_state.install_catalog(next)?;
        persist_live_catalog_snapshot(&worker_state).map_err(|message| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("persist metadata catalog: {message}"),
            )
        })?;
        worker_state.dataset_list().map(Json)
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
}

/// Deterministic phase-1 predictor. It exercises the complete prompt transport and stale-revision
/// handling without coupling the editor to a model runtime. The real SAM worker implements this
/// same contract and replaces this predictor when a checkpoint is configured.
async fn list_sam_work_areas(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<SamWorkArea>>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .list_work_areas(&identity.0, &dataset)
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn create_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamWorkAreaCreate>,
) -> Result<(StatusCode, Json<SamWorkArea>), ApiError> {
    let root = state.resolve_dataset(&dataset)?;
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let shape = session.summary().voxel_shape_xyz.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "dataset has no spatial shape".into(),
        )
    })?;
    let (h_axis, v_axis, cut_axis) = request.plane.axes();
    if u64::from(request.bounds[2]) > shape[h_axis]
        || u64::from(request.bounds[3]) > shape[v_axis]
        || u64::from(request.z) >= shape[cut_axis]
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "SAM work area lies outside the dataset".into(),
        ));
    }
    state
        .sam_masks
        .create_work_area(identity.0, dataset, request)
        .map(|area| (StatusCode::CREATED, Json(area)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn get_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamWorkArea>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .work_area(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn update_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<SamWorkAreaUpdate>,
) -> Result<Json<SamWorkArea>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .update_work_area(&identity.0, &dataset, &id, request)
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision changed") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

async fn delete_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .delete_work_area(&identity.0, &dataset, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    state
        .auth
        .audit(
            &identity.0,
            "sam.work_area_delete",
            &format!("{dataset}/{id}"),
        )
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_sam_work_area_preview(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    state.resolve_dataset(&dataset)?;
    let bytes = state
        .sam_masks
        .preview(&identity.0, &dataset, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    ))
}

async fn clear_sam_work_area(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamWorkArea>, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .clear_work_area(&identity.0, &dataset, &id)
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn create_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamMaskSessionCreate>,
) -> Result<(StatusCode, Json<SamMaskSessionState>), ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .create(identity.0, dataset, request.z)
        .map(|session| (StatusCode::CREATED, Json(session)))
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn patch_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SamMaskSessionState>, ApiError> {
    state.resolve_dataset(&dataset)?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type != SAM_MASK_PATCH_CONTENT_TYPE {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("SAM mask patches require {SAM_MASK_PATCH_CONTENT_TYPE}"),
        ));
    }
    let patch =
        decode_sam_mask_patch(&body).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .sam_masks
        .patch(&identity.0, &dataset, &id, patch)
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision changed") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

async fn delete_sam_mask_session(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state.resolve_dataset(&dataset)?;
    state
        .sam_masks
        .delete(&identity.0, &dataset, &id)
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sam_preview(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamPreviewRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let response = compute_sam_preview(&state, &identity.0, &dataset, request).await?;
    let bytes = encode_sam_preview_binary(&response).map_err(|message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not encode SAM preview: {message}"),
        )
    })?;
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    ))
}

async fn compute_sam_preview(
    state: &AppState,
    owner: &str,
    dataset: &str,
    request: SamPreviewRequest,
) -> Result<SamPreviewResponse, ApiError> {
    let selected_model = match request.model_revision_id.as_deref() {
        Some(revision) => match state
            .model_catalog
            .get(revision)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
        {
            Some(model) => Some(model),
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "selected segmentation model revision is not installed".into(),
                ));
            }
        },
        None if !state
            .model_catalog
            .list()
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
            .is_empty() =>
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "a segmentation model revision must be selected".into(),
            ));
        }
        None => None,
    };
    if let Some(model) = &selected_model {
        if !model.interactive_planes.contains(&request.plane) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "selected model does not accept {} interactive crops",
                    request.plane.label()
                ),
            ));
        }
        let supports = |capability| model.prompts.contains(&capability);
        if request.prompts.points.iter().any(|point| point.positive)
            && !supports(SegmentationPromptCapability::PositivePoints)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selected model does not accept positive points".into(),
            ));
        }
        if request.prompts.points.iter().any(|point| !point.positive)
            && !supports(SegmentationPromptCapability::NegativePoints)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selected model does not accept negative points".into(),
            ));
        }
        if !request.prompts.boxes.is_empty() && !supports(SegmentationPromptCapability::Boxes) {
            return Err((
                StatusCode::BAD_REQUEST,
                "selected model does not accept box prompts".into(),
            ));
        }
        if request.prompts.mask_session.is_some()
            && !supports(SegmentationPromptCapability::DenseMask)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "selected model does not accept drawn mask prompts".into(),
            ));
        }
    }
    let root = state.resolve_dataset(&dataset)?;
    let work_area = request
        .work_area_id
        .as_deref()
        .map(|id| state.sam_masks.work_area(owner, dataset, id))
        .transpose()
        .map_err(|message| (StatusCode::NOT_FOUND, message))?;
    if let Some(area) = &work_area {
        if area.plane != request.plane {
            return Err((
                StatusCode::CONFLICT,
                "SAM work-area plane changed before preview".into(),
            ));
        }
        if area.model_revision_id != request.model_revision_id {
            return Err((
                StatusCode::CONFLICT,
                "selected model revision differs from the SAM work area".into(),
            ));
        }
        if area.prompts.revision != request.prompts.revision
            || area.prompts.z != request.prompts.z
            || area.prompts.points != request.prompts.points
            || area.prompts.boxes != request.prompts.boxes
            || area.prompts.mask_session != request.prompts.mask_session
            || area.image_recipe.revision != request.image_recipe_revision
        {
            return Err((
                StatusCode::CONFLICT,
                "SAM work area changed before preview".into(),
            ));
        }
    }
    let mask_bounds = request
        .prompts
        .mask_session
        .as_ref()
        .map(|reference| {
            state
                .sam_masks
                .bounds(owner, dataset, reference, request.prompts.z)
        })
        .transpose()
        .map_err(|message| (StatusCode::CONFLICT, message))?
        .flatten();
    if !sam_prompts_have_seed(&request.prompts) && mask_bounds.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "add a positive point, box, or mask stroke before preview".into(),
        ));
    }
    let prompt_bounds =
        merge_bounds(sam_prompt_bounds(&request), mask_bounds).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "add a positive point, box, or mask stroke before preview".into(),
            )
        })?;
    let selected_worker = request
        .model_revision_id
        .as_deref()
        .map(|revision| state.model_catalog.worker(revision))
        .transpose()
        .map_err(|message| (StatusCode::SERVICE_UNAVAILABLE, message))?
        .flatten();
    let response = if let Some(worker) = selected_worker {
        let session = state
            .sessions
            .session_for(&dataset, &root)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        let z = request.prompts.z;
        let cut_axis = request.plane.axes().2;
        let recipe_revision = request.image_recipe_revision;
        let image_dataset = dataset.to_owned();
        let work_area_bounds = work_area.as_ref().map(|area| area.bounds.map(f64::from));
        let plane = request.plane;
        let image_recipe = work_area.as_ref().map(|area| area.image_recipe.clone());
        let image = scoped_blocking(move || {
            const CONTEXT: f64 = 128.0;
            // The work area limits where prompts may be placed; it need not all be decoded for
            // every object. Keep inference local to the actual prompts, with enough surrounding
            // image context for SAM, and clip that crop to the durable work area. A box remains a
            // stable crop when positive/negative points are subsequently added inside it, so the
            // worker can reuse its image embedding.
            let mut bounds = [
                prompt_bounds[0] - CONTEXT,
                prompt_bounds[1] - CONTEXT,
                prompt_bounds[2] + CONTEXT,
                prompt_bounds[3] + CONTEXT,
            ];
            if let Some(area) = work_area_bounds {
                bounds[0] = bounds[0].max(area[0]);
                bounds[1] = bounds[1].max(area[1]);
                bounds[2] = bounds[2].min(area[2]);
                bounds[3] = bounds[3].min(area[3]);
            }
            let mut session = session;
            if let Some(recipe) = &image_recipe {
                apply_sam_image_recipe(&mut session, recipe)?;
            }
            let crop = portable_plane_crop_rgba(&session, cut_axis, z, bounds, 1024)?;
            let rgb = rgba_over_black_rgb(&crop.rgba);
            Ok::<_, String>(SamImage {
                key: format!(
                    "{image_dataset}:plane={plane:?}:z={}:level={}:crop={:?}:{:?}:recipe={recipe_revision}",
                    crop.z, crop.level, crop.origin_xy, crop.extent_xy
                ),
                rgb,
                width: crop.width as usize,
                height: crop.height as usize,
                crop_origin: crop.origin_xy,
                crop_extent: crop.extent_xy,
            })
        })
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("SAM image preparation stopped: {error}"),
            )
        })?
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        // Every durable work area owns a mask session, including a newly created area with no
        // painted tiles. SAM's "no mask prompt" embedding is not equivalent to supplying a
        // 256x256 plane of zero logits, so only materialize mask input when the sparse mask has
        // actual foreground or background pixels.
        let mask_input = if mask_bounds.is_some() {
            request
                .prompts
                .mask_session
                .as_ref()
                .map(|reference| {
                    state.sam_masks.logits(
                        owner,
                        dataset,
                        reference,
                        request.prompts.z,
                        image.crop_origin,
                        image.crop_extent,
                    )
                })
                .transpose()
                .map_err(|message| (StatusCode::CONFLICT, message))?
        } else {
            None
        };
        worker
            .preview(image, request.prompts, mask_input, recipe_revision)
            .await
            .map_err(|message| (StatusCode::SERVICE_UNAVAILABLE, message))?
    } else {
        let candidates = [0.84_f32, 0.91, 0.87]
            .into_iter()
            .enumerate()
            .map(|(candidate, score)| SamMaskCandidate {
                candidate: candidate as u32,
                score,
                mask: None,
                boundary: ellipse_boundary(prompt_bounds, [0.86, 1.0, 1.14][candidate]),
            })
            .collect();
        SamPreviewResponse {
            prompt_revision: request.prompts.revision,
            image_recipe_revision: request.image_recipe_revision,
            candidates,
            selected_candidate: 1,
            predictor: "deterministic-development".into(),
        }
    };
    if let Some(id) = request.work_area_id.as_deref() {
        state
            .sam_masks
            .record_preview(
                owner,
                dataset,
                id,
                request.model_revision_id.clone(),
                &response,
            )
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    }
    Ok(response)
}

fn apply_sam_image_recipe(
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

async fn sam_start_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamPropagationRequest>,
) -> Result<(StatusCode, Json<SamPropagationStatus>), ApiError> {
    let worker = state.sam.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    if !sam_prompts_have_seed(&request.prompts) {
        return Err((
            StatusCode::BAD_REQUEST,
            "add a positive point, box, or mask stroke before propagation".into(),
        ));
    }
    let bounds = sam_prompt_bounds_for(&request.prompts).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "add a positive point, box, or mask stroke before propagation".into(),
        )
    })?;
    if request.z_start > request.z_end
        || request.prompts.z < request.z_start
        || request.prompts.z > request.z_end
    {
        return Err((StatusCode::BAD_REQUEST, "invalid SAM z range".into()));
    }
    let session = state
        .sessions
        .session_for(&dataset, &root)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let shape_z = session
        .summary()
        .voxel_shape_xyz
        .map(|shape| shape[2])
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "dataset does not expose a z extent".into(),
            )
        })?;
    if u64::from(request.z_end) >= shape_z {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("SAM z range exceeds dataset depth {shape_z}"),
        ));
    }
    let image_dataset = dataset.clone();
    let image_revision = request.image_recipe_revision;
    let z_start = request.z_start;
    let z_end = request.z_end;
    let images = scoped_blocking(move || {
        const CONTEXT: f64 = 128.0;
        let crop_bounds = [
            bounds[0] - CONTEXT,
            bounds[1] - CONTEXT,
            bounds[2] + CONTEXT,
            bounds[3] + CONTEXT,
        ];
        let mut images = Vec::with_capacity((z_end - z_start + 1) as usize);
        for z in z_start..=z_end {
            let crop = portable_xy_crop_rgba(&session, z, crop_bounds, 1024)?;
            let rgb = rgba_over_black_rgb(&crop.rgba);
            images.push(SamImage {
                key: format!(
                    "{image_dataset}:z={}:level={}:crop={:?}:{:?}:recipe={image_revision}",
                    crop.z, crop.level, crop.origin_xy, crop.extent_xy
                ),
                rgb,
                width: crop.width as usize,
                height: crop.height as usize,
                crop_origin: crop.origin_xy,
                crop_extent: crop.extent_xy,
            });
        }
        Ok::<_, String>(images)
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("SAM z-stack preparation stopped: {error}"),
        )
    })?
    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let status = worker
        .start_propagation(dataset, identity.0, images, request)
        .map_err(sam_propagation_error)?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

async fn sam_propagation_status(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamPropagationStatus>, ApiError> {
    let worker = state.sam.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let status = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&status, &dataset)?;
    Ok(Json(status))
}

async fn sam_propagation_slice(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id, z)): AxumPath<(String, String, u32)>,
) -> Result<impl IntoResponse, ApiError> {
    let worker = state.sam.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let status = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&status, &dataset)?;
    let preview = worker
        .propagation_preview(&id, &identity.0, z)
        .map_err(sam_propagation_error)?;
    let bytes = encode_sam_preview_binary(&preview).map_err(|message| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not encode SAM propagation slice: {message}"),
        )
    })?;
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(SAM_PREVIEW_BINARY_CONTENT_TYPE),
        )],
        bytes,
    ))
}

async fn sam_correct_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(correction): Json<SamPropagationCorrection>,
) -> Result<Json<SamPropagationStatus>, ApiError> {
    let worker = state.sam.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&current, &dataset)?;
    let status = worker
        .correct_propagation(id, identity.0, correction)
        .await
        .map_err(sam_propagation_error)?;
    Ok(Json(status))
}

async fn sam_commit_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
    Json(request): Json<SamPropagationCommitRequest>,
) -> Result<Json<SamAcceptResponse>, ApiError> {
    if request.result_name.trim().is_empty() || request.label_id == 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            "propagated SAM result requires a name and nonzero label ID".into(),
        ));
    }
    let worker = state.sam.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&current, &dataset)?;
    let (status, masks) = worker
        .begin_propagation_commit(&id, &identity.0, request.expected_revision)
        .map_err(sam_propagation_error)?;
    let root = state.resolve_dataset(&dataset)?;
    let result_name = request.result_name.trim().to_owned();
    let label_id = request.label_id;
    let provenance = serde_json::json!({
        "schema": "rozt.sam.propagation-commit/v1",
        "actor": identity.0.clone(),
        "dataset": dataset.clone(),
        "propagationId": id.clone(),
        "revision": status.revision,
        "promptRevision": status.prompt_revision,
        "seedZ": status.seed_z,
        "zStart": status.z_start,
        "zEnd": status.z_end,
        "direction": status.direction,
        "predictor": "blockflow-sam2.1-video",
    });
    let publication = scoped_blocking(move || {
        let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(&root, 0, 0)
            .map_err(|error| error.to_string())?;
        let sparse = masks
            .iter()
            .map(|(z, mask)| {
                (
                    *z as usize,
                    blockflow::label_publish::SparseBinaryMask {
                        width: mask.width as usize,
                        height: mask.height as usize,
                        origin_xy: mask.origin_xy,
                        extent_xy: mask.extent_xy,
                        runs: &mask.runs,
                    },
                )
            })
            .collect::<Vec<_>>();
        let spacing_zyx = pyramid.voxel_size();
        blockflow::label_publish::publish_sparse_volume_segmentation(
            &pyramid,
            &result_name,
            &sparse,
            label_id,
            blockflow::label_publish::ObjectTableMeasurement {
                spacing_xyz: [spacing_zyx[2], spacing_zyx[1], spacing_zyx[0]],
                selected_score: 1.0,
                class_id: 0,
            },
            Some(&provenance),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("SAM volume publication stopped: {error}"))
    .and_then(|result| result);
    match publication {
        Ok(published) => {
            worker
                .finish_propagation_commit(&id, &identity.0, Ok(()))
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
            state
                .features
                .invalidate_discovery()
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
            state
                .auth
                .audit(
                    &identity.0,
                    "sam.propagation.commit",
                    &format!("{dataset}/{}", published.name),
                )
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
            Ok(Json(SamAcceptResponse {
                result_name: published.name,
                label_id: published.label_id,
                foreground_voxels: published.foreground_voxels,
            }))
        }
        Err(message) => {
            let _ = worker.finish_propagation_commit(&id, &identity.0, Err(message.clone()));
            Err((StatusCode::BAD_REQUEST, message))
        }
    }
}

async fn sam_cancel_propagation(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<SamPropagationStatus>, ApiError> {
    let worker = state.sam.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "SAM propagation requires a configured checkpoint".into(),
        )
    })?;
    let current = worker
        .propagation_status(&id, &identity.0)
        .map_err(sam_propagation_error)?;
    require_propagation_dataset(&current, &dataset)?;
    worker
        .cancel_propagation(&id, &identity.0)
        .map(Json)
        .map_err(sam_propagation_error)
}

fn require_propagation_dataset(
    status: &SamPropagationStatus,
    dataset: &str,
) -> Result<(), ApiError> {
    if status.dataset == dataset {
        Ok(())
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "SAM propagation session does not exist for this dataset".into(),
        ))
    }
}

fn sam_propagation_error(message: String) -> ApiError {
    let status = if message.contains("does not exist") {
        StatusCode::NOT_FOUND
    } else if message.contains("stale") || message.contains("not ready") {
        StatusCode::CONFLICT
    } else if message.contains("busy") || message.contains("active SAM") {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, message)
}

fn apply_sam_corrections(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
) -> Result<SamRleMask, String> {
    if corrections.is_empty() {
        return Ok(mask.clone());
    }
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or_else(|| "SAM mask dimensions overflow".to_owned())?;
    let mut base = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let end = base
            .len()
            .checked_add(*run as usize)
            .filter(|end| *end <= pixels)
            .ok_or_else(|| "SAM mask RLE exceeds its dimensions".to_owned())?;
        base.resize(end, foreground);
        foreground = !foreground;
    }
    if base.len() != pixels {
        return Err("SAM mask RLE is shorter than its dimensions".into());
    }
    let strokes = corrections
        .iter()
        .map(|stroke| {
            let shape = match stroke.shape {
                SamMaskShape::Brush => MaskRasterShape::Brush(stroke.radius_level_zero as f32),
                SamMaskShape::Polygon => MaskRasterShape::Polygon,
            };
            let value = match stroke.mode {
                SamMaskMode::Add => Some(true),
                SamMaskMode::Subtract => Some(false),
                SamMaskMode::Erase => None,
            };
            let points = stroke
                .points
                .iter()
                .map(|point| {
                    [
                        (point[0] - mask.origin_xy[0]) as f32,
                        (point[1] - mask.origin_xy[1]) as f32,
                    ]
                })
                .collect::<Vec<_>>();
            (shape, value, points)
        })
        .collect::<Vec<_>>();
    let corrected = apply_binary_mask_strokes(
        &base,
        [mask.width as usize, mask.height as usize],
        [
            mask.extent_xy[0].ceil().max(1.0) as usize,
            mask.extent_xy[1].ceil().max(1.0) as usize,
        ],
        &strokes,
    )?;
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in corrected {
        if value == current {
            length = length
                .checked_add(1)
                .ok_or_else(|| "corrected SAM mask is too large".to_owned())?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Ok(SamRleMask {
        runs,
        ..mask.clone()
    })
}

fn decode_sam_rle(mask: &SamRleMask) -> Result<Vec<bool>, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or_else(|| "SAM mask dimensions overflow".to_owned())?;
    let mut decoded = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let end = decoded
            .len()
            .checked_add(*run as usize)
            .filter(|end| *end <= pixels)
            .ok_or_else(|| "SAM mask RLE exceeds its dimensions".to_owned())?;
        decoded.resize(end, foreground);
        foreground = !foreground;
    }
    if decoded.len() != pixels {
        return Err("SAM mask RLE is shorter than its dimensions".into());
    }
    Ok(decoded)
}

struct OwnedSamXySlice {
    z: usize,
    width: usize,
    height: usize,
    origin_xy: [f64; 2],
    extent_xy: [f64; 2],
    runs: Vec<u32>,
}

fn encode_binary_runs(values: impl IntoIterator<Item = bool>) -> Result<Vec<u32>, String> {
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in values {
        if value == current {
            length = length.checked_add(1).ok_or("SAM mask run is too large")?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Ok(runs)
}

/// Convert a mask drawn on XZ or YZ into ordinary one-voxel-thick XY masks, one per Z plane.
/// This lets the existing atomic sparse-volume publisher retain the exact side-plane geometry.
fn sam_side_mask_as_xy_slices(
    mask: &SamRleMask,
    plane: OrthogonalPlane,
    cut_index: usize,
) -> Result<Vec<OwnedSamXySlice>, String> {
    if !matches!(plane, OrthogonalPlane::Xz | OrthogonalPlane::Yz) {
        return Err("side-mask conversion requires XZ or YZ".into());
    }
    let decoded = decode_sam_rle(mask)?;
    let width = mask.width as usize;
    let z0 = mask.origin_xy[1].floor().max(0.0) as usize;
    let z1 = (mask.origin_xy[1] + mask.extent_xy[1]).ceil().max(0.0) as usize;
    let mut slices = Vec::new();
    for z in z0..z1 {
        let row = (((z as f64 + 0.5 - mask.origin_xy[1]) / mask.extent_xy[1])
            * f64::from(mask.height))
        .floor()
        .clamp(0.0, f64::from(mask.height.saturating_sub(1))) as usize;
        let values = decoded[row * width..(row + 1) * width].iter().copied();
        let values = values.collect::<Vec<_>>();
        if !values.iter().any(|value| *value) {
            continue;
        }
        let (slice_width, slice_height, origin_xy, extent_xy) = match plane {
            OrthogonalPlane::Xz => (
                width,
                1,
                [mask.origin_xy[0], cut_index as f64],
                [mask.extent_xy[0], 1.0],
            ),
            OrthogonalPlane::Yz => (
                1,
                width,
                [cut_index as f64, mask.origin_xy[0]],
                [1.0, mask.extent_xy[0]],
            ),
            OrthogonalPlane::Xy => unreachable!(),
        };
        slices.push(OwnedSamXySlice {
            z,
            width: slice_width,
            height: slice_height,
            origin_xy,
            extent_xy,
            runs: encode_binary_runs(values)?,
        });
    }
    if slices.is_empty() {
        return Err("side-plane SAM mask has no foreground voxels".into());
    }
    Ok(slices)
}

fn sam_mask_digest(mask: &SamRleMask) -> String {
    let mut digest = Sha256::new();
    digest.update(b"rozt.final-binary-mask/v1\0");
    digest.update(mask.width.to_le_bytes());
    digest.update(mask.height.to_le_bytes());
    for value in mask.origin_xy.into_iter().chain(mask.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    for run in &mask.runs {
        digest.update(run.to_le_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn sam_correction_counts(
    proposal: &SamRleMask,
    corrected: &SamRleMask,
) -> Result<(u64, u64), String> {
    if proposal.width != corrected.width
        || proposal.height != corrected.height
        || proposal.origin_xy != corrected.origin_xy
        || proposal.extent_xy != corrected.extent_xy
    {
        return Err("corrected SAM mask changed its coordinate transform".into());
    }
    let proposal = decode_sam_rle(proposal)?;
    let corrected = decode_sam_rle(corrected)?;
    Ok(proposal.into_iter().zip(corrected).fold(
        (0, 0),
        |(added, removed), (before, after)| match (before, after) {
            (false, true) => (added + 1, removed),
            (true, false) => (added, removed + 1),
            _ => (added, removed),
        },
    ))
}

async fn sam_accept(
    State(state): State<AppState>,
    Extension(identity): Extension<Identity>,
    AxumPath(dataset): AxumPath<String>,
    Json(request): Json<SamAcceptRequest>,
) -> Result<Json<SamAcceptResponse>, ApiError> {
    if let Some(class) = &request.annotation_class {
        if class.class_id == 0 || class.name.trim().is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "an annotation type needs a nonzero ID and a name".into(),
            ));
        }
        if request
            .label_schema_revision_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "a named annotation type requires a schema revision".into(),
            ));
        }
    }
    if let Some(work_area_id) = request.preview.work_area_id.as_deref() {
        let area = state
            .sam_masks
            .work_area(&identity.0, &dataset, work_area_id)
            .map_err(|message| (StatusCode::NOT_FOUND, message))?;
        let expected_class = area.active_class_id.and_then(|class_id| {
            area.label_schema
                .as_ref()?
                .classes
                .iter()
                .find(|class| class.class_id == class_id)
                .cloned()
        });
        let expected_schema = area
            .label_schema
            .as_ref()
            .map(|schema| schema.revision_id.as_str());
        if expected_class != request.annotation_class
            || expected_schema != request.label_schema_revision_id.as_deref()
        {
            return Err((
                StatusCode::CONFLICT,
                "annotation type differs from the SAM work area".into(),
            ));
        }
    }
    let label_id = match request.mode {
        SamAcceptMode::NewResult => 1,
        SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract => {
            request.label_id.filter(|id| *id != 0).ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "editing an existing result requires a nonzero labelId".into(),
                )
            })?
        }
    };
    let root = state.resolve_dataset(&dataset)?;
    let preview =
        compute_sam_preview(&state, &identity.0, &dataset, request.preview.clone()).await?;
    if preview.prompt_revision != request.preview.prompts.revision
        || preview.image_recipe_revision != request.preview.image_recipe_revision
    {
        return Err((StatusCode::CONFLICT, "SAM preview inputs changed".into()));
    }
    let candidate = preview
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate == request.candidate)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "SAM candidate does not exist".into(),
            )
        })?;
    let candidate_score = candidate.score;
    let proposal_mask = candidate.mask.ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the configured SAM predictor did not return a publishable mask".into(),
        )
    })?;
    let mask = apply_sam_corrections(&proposal_mask, &request.corrections)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let (added_pixels, removed_pixels) = sam_correction_counts(&proposal_mask, &mask)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let final_mask_sha256 = sam_mask_digest(&mask);
    let accepted_mask = mask.clone();
    let correction_revision = request.corrections.len() as u64;
    let annotation_class_id = request
        .annotation_class
        .as_ref()
        .map(|class| class.class_id)
        .unwrap_or(0);
    let result_name = request.result_name.trim().to_owned();
    let work_area_id = request.preview.work_area_id.clone();
    let mode = request.mode;
    let plane = request.preview.plane;
    let z = request.preview.prompts.z as usize;
    let operation = match mode {
        SamAcceptMode::NewResult => "newResult",
        SamAcceptMode::Add => "add",
        SamAcceptMode::Replace => "replace",
        SamAcceptMode::Subtract => "subtract",
    };
    let provenance = serde_json::json!({
        "schema": "rozt.sam.commit/v1",
        "actor": identity.0.clone(),
        "dataset": dataset.clone(),
        "workAreaId": work_area_id,
        "operation": operation,
        "labelId": label_id,
        "z": z,
        "candidate": request.candidate,
        "promptRevision": request.preview.prompts.revision,
        "imageRecipeRevision": request.preview.image_recipe_revision,
        "predictor": preview.predictor,
        "modelRevisionId": request.preview.model_revision_id,
        "annotationClass": request.annotation_class,
        "labelSchemaRevisionId": request.label_schema_revision_id,
        "correctionRevision": correction_revision,
        "addedPixels": added_pixels,
        "removedPixels": removed_pixels,
        "finalMaskSha256": final_mask_sha256,
    });
    let published = scoped_blocking(move || {
        let pyramid = blockflow::ome_zarr::OmeVolumePyramid::open(&root, 0, 0)
            .map_err(|error| error.to_string())?;
        let sparse_mask = blockflow::label_publish::SparseBinaryMask {
            width: mask.width as usize,
            height: mask.height as usize,
            origin_xy: mask.origin_xy,
            extent_xy: mask.extent_xy,
            runs: &mask.runs,
        };
        let spacing_zyx = pyramid.voxel_size();
        let measurement = blockflow::label_publish::ObjectTableMeasurement {
            spacing_xyz: [spacing_zyx[2], spacing_zyx[1], spacing_zyx[0]],
            selected_score: candidate_score,
            class_id: annotation_class_id,
        };
        match (plane, mode) {
            (OrthogonalPlane::Xy, SamAcceptMode::NewResult) => {
                blockflow::label_publish::publish_sparse_plane_segmentation(
                    &pyramid,
                    &result_name,
                    z,
                    sparse_mask,
                    label_id,
                    measurement,
                    Some(&provenance),
                )
            }
            (
                OrthogonalPlane::Xy,
                SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract,
            ) => {
                let edit_mode = match mode {
                    SamAcceptMode::Add => blockflow::label_publish::LabelEditMode::Add,
                    SamAcceptMode::Replace => blockflow::label_publish::LabelEditMode::Replace,
                    SamAcceptMode::Subtract => blockflow::label_publish::LabelEditMode::Subtract,
                    SamAcceptMode::NewResult => unreachable!(),
                };
                blockflow::label_publish::edit_sparse_plane_segmentation(
                    &pyramid,
                    &result_name,
                    z,
                    sparse_mask,
                    label_id,
                    edit_mode,
                    measurement,
                    Some(&provenance),
                )
            }
            (OrthogonalPlane::Xz | OrthogonalPlane::Yz, SamAcceptMode::NewResult) => {
                let owned = match sam_side_mask_as_xy_slices(&mask, plane, z) {
                    Ok(owned) => owned,
                    Err(message) => return Err(message),
                };
                let masks = owned
                    .iter()
                    .map(|slice| {
                        (
                            slice.z,
                            blockflow::label_publish::SparseBinaryMask {
                                width: slice.width,
                                height: slice.height,
                                origin_xy: slice.origin_xy,
                                extent_xy: slice.extent_xy,
                                runs: &slice.runs,
                            },
                        )
                    })
                    .collect::<Vec<_>>();
                blockflow::label_publish::publish_sparse_volume_segmentation(
                    &pyramid,
                    &result_name,
                    &masks,
                    label_id,
                    measurement,
                    Some(&provenance),
                )
            }
            (
                OrthogonalPlane::Xz | OrthogonalPlane::Yz,
                SamAcceptMode::Add | SamAcceptMode::Replace | SamAcceptMode::Subtract,
            ) => {
                let owned = match sam_side_mask_as_xy_slices(&mask, plane, z) {
                    Ok(owned) => owned,
                    Err(message) => return Err(message),
                };
                let requested_mode = match mode {
                    SamAcceptMode::Add => blockflow::label_publish::LabelEditMode::Add,
                    SamAcceptMode::Replace => blockflow::label_publish::LabelEditMode::Replace,
                    SamAcceptMode::Subtract => blockflow::label_publish::LabelEditMode::Subtract,
                    SamAcceptMode::NewResult => unreachable!(),
                };
                let mut published = None;
                for (index, slice) in owned.iter().enumerate() {
                    // Replace clears the old ID once. Further planes add the remainder of the
                    // new side-plane mask instead of clearing what the preceding plane wrote.
                    let edit_mode = if requested_mode
                        == blockflow::label_publish::LabelEditMode::Replace
                        && index > 0
                    {
                        blockflow::label_publish::LabelEditMode::Add
                    } else {
                        requested_mode
                    };
                    published = Some(
                        match blockflow::label_publish::edit_sparse_plane_segmentation(
                            &pyramid,
                            &result_name,
                            slice.z,
                            blockflow::label_publish::SparseBinaryMask {
                                width: slice.width,
                                height: slice.height,
                                origin_xy: slice.origin_xy,
                                extent_xy: slice.extent_xy,
                                runs: &slice.runs,
                            },
                            label_id,
                            edit_mode,
                            measurement,
                            Some(&provenance),
                        ) {
                            Ok(published) => published,
                            Err(error) => return Err(error.to_string()),
                        },
                    );
                }
                Ok(published.expect("side-mask conversion rejects an empty mask"))
            }
        }
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("SAM publication stopped: {error}"),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    state
        .features
        .invalidate_discovery()
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    if let Some(work_area_id) = request.preview.work_area_id.as_deref() {
        state
            .sam_masks
            .record_publication(
                &identity.0,
                &dataset,
                work_area_id,
                SamWorkAreaPublishedResult {
                    result_name: published.name.clone(),
                    label_id: published.label_id,
                    foreground_voxels: published.foreground_voxels,
                    model_revision_id: request.preview.model_revision_id.clone(),
                    annotation_class: request.annotation_class.clone(),
                    label_schema_revision_id: request.label_schema_revision_id.clone(),
                    prompt_revision: request.preview.prompts.revision,
                    correction_revision,
                    added_pixels,
                    removed_pixels,
                    selected_score: Some(candidate_score),
                    final_mask_sha256: final_mask_sha256.clone(),
                },
                &accepted_mask,
            )
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    }
    state
        .auth
        .audit(
            &identity.0,
            "sam.accept",
            &format!("{dataset}/{}", published.name),
        )
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    Ok(Json(SamAcceptResponse {
        result_name: published.name,
        label_id: published.label_id,
        foreground_voxels: published.foreground_voxels,
    }))
}

fn sam_prompt_bounds(request: &SamPreviewRequest) -> Option<[f64; 4]> {
    sam_prompt_bounds_for(&request.prompts)
}

fn sam_prompts_have_seed(prompts: &SamPromptSet) -> bool {
    prompts.points.iter().any(|point| point.positive)
        || !prompts.boxes.is_empty()
        || !prompts.mask_strokes.is_empty()
}

fn merge_bounds(left: Option<[f64; 4]>, right: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (left, right) {
        (Some(left), Some(right)) => Some([
            left[0].min(right[0]),
            left[1].min(right[1]),
            left[2].max(right[2]),
            left[3].max(right[3]),
        ]),
        (Some(bounds), None) | (None, Some(bounds)) => Some(bounds),
        (None, None) => None,
    }
}

fn sam_prompt_bounds_for(prompts: &SamPromptSet) -> Option<[f64; 4]> {
    let mut bounds = None::<[f64; 4]>;
    let mut include = |candidate: [f64; 4]| {
        bounds = Some(match bounds {
            Some(current) => [
                current[0].min(candidate[0]),
                current[1].min(candidate[1]),
                current[2].max(candidate[2]),
                current[3].max(candidate[3]),
            ],
            None => candidate,
        });
    };
    for item in &prompts.boxes {
        include([
            item.min_xy[0],
            item.min_xy[1],
            item.max_xy[0],
            item.max_xy[1],
        ]);
    }
    for point in &prompts.points {
        include([
            point.xy[0] - 36.0,
            point.xy[1] - 36.0,
            point.xy[0] + 36.0,
            point.xy[1] + 36.0,
        ]);
    }
    for stroke in &prompts.mask_strokes {
        for point in &stroke.points {
            include([
                point[0] - stroke.radius_level_zero,
                point[1] - stroke.radius_level_zero,
                point[0] + stroke.radius_level_zero,
                point[1] + stroke.radius_level_zero,
            ]);
        }
    }
    bounds
}

fn ellipse_boundary(bounds: [f64; 4], scale: f64) -> Vec<[f64; 2]> {
    let centre = [(bounds[0] + bounds[2]) * 0.5, (bounds[1] + bounds[3]) * 0.5];
    let radius = [
        ((bounds[2] - bounds[0]).abs() * 0.5).max(1.0) * scale,
        ((bounds[3] - bounds[1]).abs() * 0.5).max(1.0) * scale,
    ];
    let mut boundary = (0..64)
        .map(|step| {
            let angle = std::f64::consts::TAU * step as f64 / 64.0;
            [
                centre[0] + radius[0] * angle.cos(),
                centre[1] + radius[1] * angle.sin(),
            ]
        })
        .collect::<Vec<_>>();
    boundary.push(boundary[0]);
    boundary
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PlateRecord {
    summary: PlateListEntry,
    directory: PathBuf,
    metadata: serde_json::Value,
    #[serde(skip, default)]
    detail: Option<PlateDetail>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PlateCatalog {
    records: Vec<PlateRecord>,
}

async fn list_plates(State(state): State<AppState>) -> Result<Json<Vec<PlateListEntry>>, ApiError> {
    let snapshot = state.catalog_snapshot()?;
    Ok(Json(
        snapshot
            .plates
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect(),
    ))
}

async fn get_plate(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PlateDetail>, ApiError> {
    let snapshot = state.catalog_snapshot()?;
    let record = snapshot
        .plates
        .records
        .iter()
        .find(|record| record.summary.id == id)
        .cloned()
        .ok_or_else(|| (StatusCode::NOT_FOUND, "unknown plate".to_owned()))?;
    if let Some(detail) = record.detail {
        return Ok(Json(detail));
    }
    let datasets = snapshot.datasets.clone();
    let overlays = snapshot.overlays.clone();
    let computed = record.clone();
    let detail = scoped_blocking(move || plate_detail(&computed, &datasets, &overlays))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "plate detail task failed".to_owned(),
            )
        })?;
    let _gate = state.catalog_scan.gate.lock().ok();
    if let Ok(current) = state.catalog_snapshot() {
        let mut next = (*current).clone();
        if let Some(record) = next
            .plates
            .records
            .iter_mut()
            .find(|record| record.summary.id == id)
        {
            record.detail = Some(detail.clone());
        }
        let _ = state.install_catalog(next);
    }
    Ok(Json(detail))
}

fn group_attributes(directory: &Path) -> Option<serde_json::Value> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let Ok(bytes) = std::fs::read(directory.join(file)) else {
            continue;
        };
        let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        return Some(if nested {
            metadata
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            metadata
        });
    }
    None
}

fn plate_detail(
    record: &PlateRecord,
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
) -> PlateDetail {
    let plate = &record.metadata;
    let directory = &record.directory;
    let dataset_of: HashMap<&PathBuf, &String> = datasets
        .iter()
        .filter(|(name, _)| !overlays.contains_key(*name))
        .map(|(name, path)| (path, name))
        .collect();
    let names = |key: &str| -> Vec<String> {
        plate
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let rows = names("rows");
    let columns = names("columns");
    let mut wells = Vec::new();
    for well in plate
        .get("wells")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(path) = well.get("path").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if Path::new(path)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            continue;
        }
        let index = |key: &str, names: &[String]| {
            well.get(key)
                .and_then(serde_json::Value::as_u64)
                .and_then(|i| names.get(i as usize).cloned())
        };
        let mut parts = path.split('/');
        let row = index("rowIndex", &rows).unwrap_or_else(|| parts.next().unwrap_or("").to_owned());
        let column = index("columnIndex", &columns)
            .unwrap_or_else(|| path.split('/').nth(1).unwrap_or("").to_owned());
        let well_root = directory.join(path);
        let images = group_attributes(&well_root)
            .and_then(|a| {
                a.pointer("/ome/well/images")
                    .or_else(|| a.pointer("/well/images"))
                    .cloned()
            })
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let mut fields = Vec::new();
        for image in images {
            let Some(field) = image.get("path").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let image_root = well_root.join(field).canonicalize().ok();
            let dataset = image_root
                .as_ref()
                .and_then(|p| dataset_of.get(p))
                .map(|n| (*n).clone());
            let read_tracking = |name: String, root: &Path| {
                let summary = std::fs::read_dir(root.join("tracking"))
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .find_map(|entry| {
                        std::fs::read(entry.path().join("tracking-summary.json"))
                            .ok()
                            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    })?;
                let count = |key: &str| {
                    summary
                        .pointer(&format!("/counts/{key}"))
                        .and_then(serde_json::Value::as_u64)
                };
                let objects = summary
                    .pointer("/outputs/detections")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|path| Path::new(path).file_name())
                    .and_then(|name| name.to_str())?
                    .to_owned();
                Some(PlateTrackingResult {
                    dataset: name,
                    objects,
                    tracks: count("tracks"),
                    detections: count("detections"),
                })
            };
            // Tracking normally lives in the field image itself. Separate overlay datasets are
            // still recognized for old data and isolated regression fixtures.
            let mut field_tracking: Vec<PlateTrackingResult> = image_root
                .as_deref()
                .zip(dataset.clone())
                .and_then(|(root, name)| read_tracking(name, root))
                .into_iter()
                .collect();
            field_tracking.extend(
                overlays
                    .iter()
                    .filter(|(name, _)| {
                        image_root.is_some() && datasets.get(*name) == image_root.as_ref()
                    })
                    .filter_map(|(name, root)| read_tracking(name.clone(), root)),
            );
            field_tracking.sort_by(|a, b| a.dataset.cmp(&b.dataset));
            fields.push(PlateField {
                path: field.to_owned(),
                dataset,
                tracking: field_tracking,
            });
        }
        wells.push(PlateWell {
            row,
            column,
            fields,
        });
    }
    PlateDetail {
        id: record.summary.id.clone(),
        name: record.summary.name.clone(),
        path: record.summary.path.clone(),
        rows,
        columns,
        wells,
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogRescanQuery {
    #[serde(default)]
    full: bool,
}

async fn catalog_scan_status(
    State(state): State<AppState>,
) -> Result<Json<CatalogScanStatus>, ApiError> {
    Ok(Json(state.catalog_scan.status()))
}

fn mark_catalog_scan_failed(state: &AppState, message: String) {
    if let Ok(mut status) = state.catalog_scan.status.write() {
        let now = unix_now_ms();
        status.running = false;
        status.phase = "failed".into();
        status.completed_at_ms = Some(now);
        status.elapsed_ms = status
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        status.error = Some(message);
    }
}

async fn rescan_datasets(
    State(state): State<AppState>,
    Query(query): Query<CatalogRescanQuery>,
) -> Result<(StatusCode, Json<CatalogScanStatus>), ApiError> {
    let mode = if query.full {
        CatalogScanMode::FullAudit
    } else {
        CatalogScanMode::Incremental
    };
    {
        let mut status = state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })?;
        if status.running {
            return Ok((StatusCode::ACCEPTED, Json(status.clone())));
        }
        status.running = true;
        status.mode = mode;
        status.phase = "queued".into();
        status.started_at_ms = Some(unix_now_ms());
        status.completed_at_ms = None;
        status.elapsed_ms = None;
        status.error = None;
    }
    let worker = state.clone();
    tokio::spawn(async move {
        if let Err((_, message)) =
            rescan_datasets_impl(worker.clone(), true, query.full, mode).await
        {
            mark_catalog_scan_failed(&worker, message);
        }
    });
    Ok((StatusCode::ACCEPTED, Json(state.catalog_scan.status())))
}

async fn rescan_datasets_impl(
    scan_state: AppState,
    invalidate_features: bool,
    full_audit: bool,
    mode: CatalogScanMode,
) -> Result<CatalogScanStatus, ApiError> {
    let task_state = scan_state.clone();
    let result = scoped_blocking(move || {
        let _gate = task_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        if let Ok(mut status) = task_state.catalog_scan.status.write() {
            status.phase = "discovering".into();
        }
        let scan_state = &task_state;
        let config = &scan_state.registry_config;
        let (datasets, overlays, plate_catalog, manifests) =
            build_incremental_registry(config, full_audit)
                .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
        config
            .collections
            .replace_from_manifests(&manifests)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        if let Ok(mut status) = scan_state.catalog_scan.status.write() {
            status.phase = "metadata".into();
        }
        let mut entries = with_overlay_entries(
            dataset_list_entries(&datasets, &config.sources),
            &datasets,
            &overlays,
            &config.sources,
        );
        let (metadata_reused, metadata_loaded) =
            hydrate_dataset_metadata(&mut entries, &datasets, &config.catalog_index, full_audit);
        let old_catalog = scan_state.catalog_snapshot()?;
        let old_datasets = old_catalog.datasets.clone();
        let old_overlays = old_catalog.overlays.clone();
        let fingerprints = datasets
            .iter()
            .filter_map(|(name, root)| {
                zarr_metadata_revision(root)
                    .ok()
                    .map(|fingerprint| (name.clone(), fingerprint))
            })
            .collect::<HashMap<_, _>>();
        let feature_root = |name: &str,
                            dataset_map: &HashMap<String, PathBuf>,
                            overlay_map: &HashMap<String, PathBuf>| {
            overlay_map
                .get(name)
                .or_else(|| dataset_map.get(name))
                .cloned()
        };
        let mut changed_roots = HashSet::new();
        for name in old_datasets
            .keys()
            .chain(datasets.keys())
            .collect::<HashSet<_>>()
        {
            let old = feature_root(name, &old_datasets, &old_overlays);
            let new = feature_root(name, &datasets, &overlays);
            if dataset_publication_changed(
                name,
                &old_datasets,
                &datasets,
                &old_catalog.fingerprints,
                &fingerprints,
            ) {
                changed_roots.extend(old);
                changed_roots.extend(new);
                if let Some(root) = old_datasets.get(name).or_else(|| datasets.get(name)) {
                    scan_state
                        .sessions
                        .evict_dataset(name, root)
                        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
                }
            }
        }
        let revision = scan_state
            .catalog_scan
            .status()
            .catalog_revision
            .saturating_add(1);
        let persisted =
            persisted_catalog_snapshot(&datasets, &overlays, &entries, &plate_catalog, &manifests);
        config
            .catalog_index
            .save_snapshot(revision, unix_now_ms(), &persisted)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        let dataset_count = datasets.len();
        if let Some(path) = config.snapshot_path.as_deref() {
            if let Err(message) = save_catalog_snapshot(path, &datasets, &overlays) {
                eprintln!("catalog snapshot was not saved: {message}");
            }
        }
        scan_state.install_catalog(LiveCatalogSnapshot {
            identity: CatalogIdentityIndex::default(),
            datasets,
            overlays,
            fingerprints,
            entries,
            plates: plate_catalog,
            revision,
        })?;
        if invalidate_features {
            scan_state
                .features
                .invalidate_roots(&changed_roots)
                .map_err(|message| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("feature cache invalidation failed: {message}"),
                    )
                })?;
        }
        let now = unix_now_ms();
        let mut completed = scan_state.catalog_scan.status();
        completed.catalog_revision = revision;
        completed.running = false;
        completed.mode = mode;
        completed.phase = "complete".into();
        completed.completed_at_ms = Some(now);
        completed.elapsed_ms = completed
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        completed.datasets = dataset_count;
        completed.metadata_reused = metadata_reused;
        completed.metadata_loaded = metadata_loaded;
        completed.error = None;
        *scan_state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })? = completed.clone();
        Ok(completed)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "dataset rescan task failed".into(),
        )
    })?;
    result
}

fn dataset_publication_changed(
    name: &str,
    old_datasets: &HashMap<String, PathBuf>,
    new_datasets: &HashMap<String, PathBuf>,
    old_fingerprints: &HashMap<String, String>,
    new_fingerprints: &HashMap<String, String>,
) -> bool {
    old_datasets.get(name) != new_datasets.get(name)
        || old_fingerprints
            .get(name)
            .zip(new_fingerprints.get(name))
            .is_some_and(|(old, new)| old != new)
}

async fn publish_catalog_path(
    state: AppState,
    publication: DatasetPublication,
) -> Result<CatalogScanStatus, ApiError> {
    let task_state = state.clone();
    scoped_blocking(move || {
        let _gate = task_state.catalog_scan.gate.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog gate failed".into(),
            )
        })?;
        let root = task_state
            .registry_config
            .policy
            .authorize(&publication.root)
            .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
        let source = task_state
            .registry_config
            .sources
            .iter()
            .filter(|source| {
                source
                    .root
                    .as_ref()
                    .is_some_and(|source_root| root.starts_with(source_root))
            })
            .max_by_key(|source| {
                source
                    .root
                    .as_ref()
                    .map_or(0, |root| root.components().count())
            })
            .cloned()
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "published dataset is outside every catalog source".into(),
                )
            })?;
        if let Some(source_root) = source.root.as_ref() {
            let cached_subtree = root
                .strip_prefix(source_root)
                .ok()
                .and_then(|relative| relative.components().next())
                .and_then(|component| match component {
                    Component::Normal(name) => Some(source_root.join(name)),
                    _ => None,
                });
            if let Some(cached_subtree) = cached_subtree {
                task_state
                    .registry_config
                    .catalog_index
                    .remove_subtree(&source.id, &cached_subtree)
                    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
            }
        }
        if let Ok(mut status) = task_state.catalog_scan.status.write() {
            status.phase = "publishing".into();
        }
        let discovered = walk_catalog_subtree(&root, &source)
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
        let current_catalog = task_state.catalog_snapshot()?;
        let mut datasets = current_catalog.datasets.clone();
        let mut overlays = current_catalog.overlays.clone();
        let mut fingerprints = current_catalog.fingerprints.clone();
        let single_dataset = discovered.datasets.len() == 1;
        let mut published_identities = BTreeMap::new();
        for path in &discovered.datasets {
            let name = if path == &root || single_dataset {
                publication.dataset_name.clone()
            } else {
                unified_dataset_name(&task_state.registry_config, &source, path)
            };
            published_identities.insert(name.clone(), path.clone());
            datasets.insert(name, path.clone());
        }
        for overlay in &discovered.overlays {
            let name = if overlay.root == root {
                publication.dataset_name.clone()
            } else {
                unified_dataset_name(&task_state.registry_config, &source, &overlay.root)
            };
            let image = task_state
                .registry_config
                .policy
                .authorize(&overlay.source)
                .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
            published_identities.insert(name.clone(), image.clone());
            datasets.insert(name.clone(), image);
            overlays.insert(name, overlay.root.clone());
        }
        // Publication is the atomic content boundary. Invalidate old readers and persist a new
        // generation before the catalog exposes the replacement path.
        for (name, path) in &published_identities {
            task_state
                .sessions
                .evict_dataset(name, path)
                .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
            if let Ok(fingerprint) = zarr_metadata_revision(path) {
                fingerprints.insert(name.clone(), fingerprint);
            }
        }
        let mut plate_catalog = current_catalog.plates.clone();
        for record in discovered.plates {
            plate_catalog
                .records
                .retain(|existing| existing.directory != record.directory);
            plate_catalog.records.push(record);
        }
        plate_catalog
            .records
            .sort_by(|left, right| left.summary.path.cmp(&right.summary.path));
        task_state
            .registry_config
            .collections
            .upsert_manifests(&discovered.collection_manifests)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        let old_entries = current_catalog.entries.clone();
        let old_metadata = old_entries
            .iter()
            .filter_map(|entry| {
                entry
                    .metadata
                    .clone()
                    .map(|metadata| (entry.name.clone(), (entry.absolute_path.clone(), metadata)))
            })
            .collect::<HashMap<_, _>>();
        let mut entries = with_overlay_entries(
            dataset_list_entries(&datasets, &task_state.registry_config.sources),
            &datasets,
            &overlays,
            &task_state.registry_config.sources,
        );
        for entry in &mut entries {
            if let Some((path, metadata)) = old_metadata.get(&entry.name) {
                if path == &entry.absolute_path {
                    entry.metadata = Some(metadata.clone());
                }
            }
        }
        let carried_metadata = entries
            .iter()
            .filter(|entry| entry.metadata.is_some())
            .count();
        let (cached_metadata, metadata_loaded) = hydrate_dataset_metadata(
            &mut entries,
            &datasets,
            &task_state.registry_config.catalog_index,
            false,
        );
        let mut manifests = task_state
            .registry_config
            .catalog_index
            .load_snapshot::<PersistedCatalogSnapshot>()
            .ok()
            .flatten()
            .map(|(_, snapshot)| snapshot.collection_manifests)
            .unwrap_or_default();
        manifests.extend(discovered.collection_manifests);
        manifests.sort_unstable();
        manifests.dedup();
        let revision = task_state
            .catalog_scan
            .status()
            .catalog_revision
            .saturating_add(1);
        let persisted =
            persisted_catalog_snapshot(&datasets, &overlays, &entries, &plate_catalog, &manifests);
        task_state
            .registry_config
            .catalog_index
            .save_snapshot(revision, unix_now_ms(), &persisted)
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        if let Some(path) = task_state.registry_config.snapshot_path.as_deref() {
            if let Err(message) = save_catalog_snapshot(path, &datasets, &overlays) {
                eprintln!("catalog snapshot was not saved after publication: {message}");
            }
        }
        let dataset_count = datasets.len();
        task_state.install_catalog(LiveCatalogSnapshot {
            identity: CatalogIdentityIndex::default(),
            datasets,
            overlays,
            fingerprints,
            entries,
            plates: plate_catalog,
            revision,
        })?;
        task_state
            .features
            .invalidate_roots(&HashSet::from([root]))
            .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
        let now = unix_now_ms();
        let mut completed = task_state.catalog_scan.status();
        completed.catalog_revision = revision;
        completed.running = false;
        completed.mode = CatalogScanMode::Publication;
        completed.phase = "complete".into();
        completed.completed_at_ms = Some(now);
        completed.elapsed_ms = completed
            .started_at_ms
            .map(|started| now.saturating_sub(started));
        completed.datasets = dataset_count;
        completed.metadata_reused = carried_metadata.saturating_add(cached_metadata);
        completed.metadata_loaded = metadata_loaded;
        completed.error = None;
        *task_state.catalog_scan.status.write().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog scan lock failed".into(),
            )
        })? = completed.clone();
        Ok(completed)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "catalog publication task failed".into(),
        )
    })?
}

const CATALOG_SNAPSHOT_VERSION: u32 = 1;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogSnapshot {
    version: u32,
    datasets: BTreeMap<String, String>,
    overlays: BTreeMap<String, String>,
}

type RestoredCatalog = (
    HashMap<String, PathBuf>,
    HashMap<String, PathBuf>,
    Vec<DatasetListEntry>,
    PlateCatalog,
    Vec<PathBuf>,
);

fn restore_persisted_catalog(
    snapshot: PersistedCatalogSnapshot,
    policy: &LocalSourcePolicy,
) -> Result<RestoredCatalog, String> {
    let load_paths = |paths: BTreeMap<String, String>| -> HashMap<String, PathBuf> {
        paths
            .into_iter()
            .filter_map(|(name, path)| {
                is_dataset_name(&name)
                    .then(|| policy.authorize(path).ok())
                    .flatten()
                    .filter(|path| path.is_dir())
                    .map(|path| (name, path))
            })
            .collect()
    };
    let datasets = load_paths(snapshot.datasets);
    if datasets.is_empty() {
        return Err("persistent catalog contains no authorized datasets".into());
    }
    let overlays = load_paths(snapshot.overlays)
        .into_iter()
        .filter(|(name, _)| datasets.contains_key(name))
        .collect();
    let available = datasets.keys().collect::<HashSet<_>>();
    let entries = snapshot
        .entries
        .into_iter()
        .filter(|entry| available.contains(&entry.name))
        .collect();
    let manifests = snapshot
        .collection_manifests
        .into_iter()
        .filter_map(|path| policy.authorize(path).ok())
        .filter(|path| path.is_file())
        .collect();
    Ok((datasets, overlays, entries, snapshot.plates, manifests))
}

fn persisted_catalog_snapshot(
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
    entries: &[DatasetListEntry],
    plates: &PlateCatalog,
    manifests: &[PathBuf],
) -> PersistedCatalogSnapshot {
    let mut identity_records = CatalogIdentityIndex::build(datasets, overlays)
        .map(|index| {
            index
                .by_id
                .into_iter()
                .map(
                    |(id, (legacy_name, image_path, feature_path))| PersistedDatasetIdentity {
                        id,
                        legacy_name,
                        image_path: image_path.display().to_string(),
                        feature_path: feature_path.display().to_string(),
                    },
                )
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    identity_records.sort_by(|left, right| left.id.cmp(&right.id));
    PersistedCatalogSnapshot {
        identity_records,
        datasets: datasets
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        overlays: overlays
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        entries: entries.to_vec(),
        plates: plates.clone(),
        collection_manifests: manifests.to_vec(),
    }
}

fn persist_live_catalog_snapshot(state: &AppState) -> Result<(), String> {
    let live = state
        .catalog
        .read()
        .map_err(|_| "catalog snapshot lock failed")?
        .clone();
    let manifests = state
        .registry_config
        .catalog_index
        .load_snapshot::<PersistedCatalogSnapshot>()?
        .map(|(_, snapshot)| snapshot.collection_manifests)
        .unwrap_or_default();
    let snapshot = persisted_catalog_snapshot(
        &live.datasets,
        &live.overlays,
        &live.entries,
        &live.plates,
        &manifests,
    );
    state
        .registry_config
        .catalog_index
        .save_snapshot(live.revision, unix_now_ms(), &snapshot)
}

fn load_catalog_snapshot(
    path: &Path,
    policy: &LocalSourcePolicy,
) -> Result<(HashMap<String, PathBuf>, HashMap<String, PathBuf>), String> {
    if !path.is_file() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let snapshot: CatalogSnapshot = serde_json::from_reader(BufReader::new(
        File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?,
    ))
    .map_err(|error| format!("parse {}: {error}", path.display()))?;
    if snapshot.version != CATALOG_SNAPSHOT_VERSION {
        return Err(format!(
            "{} has version {}, expected {}",
            path.display(),
            snapshot.version,
            CATALOG_SNAPSHOT_VERSION
        ));
    }
    let load_paths = |paths: BTreeMap<String, String>| {
        paths
            .into_iter()
            .filter_map(|(name, path)| {
                if !is_dataset_name(&name) {
                    return None;
                }
                policy
                    .authorize(path)
                    .ok()
                    .filter(|path| path.is_dir())
                    .map(|path| (name, path))
            })
            .collect::<HashMap<_, _>>()
    };
    Ok((load_paths(snapshot.datasets), load_paths(snapshot.overlays)))
}

fn save_catalog_snapshot(
    path: &Path,
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
) -> Result<(), String> {
    let snapshot = CatalogSnapshot {
        version: CATALOG_SNAPSHOT_VERSION,
        datasets: datasets
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
        overlays: overlays
            .iter()
            .map(|(name, path)| (name.clone(), path.display().to_string()))
            .collect(),
    };
    let parent = path.parent().ok_or("catalog snapshot has no parent")?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("create {}: {error}", parent.display()))?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let file = File::create(&temporary)
        .map_err(|error| format!("create {}: {error}", temporary.display()))?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, &snapshot)
        .map_err(|error| format!("write {}: {error}", temporary.display()))?;
    writer
        .flush()
        .map_err(|error| format!("flush {}: {error}", temporary.display()))?;
    drop(writer);
    std::fs::rename(&temporary, path).map_err(|error| {
        format!(
            "replace {} with {}: {error}",
            path.display(),
            temporary.display()
        )
    })
}

async fn list_collections(
    State(state): State<AppState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, ApiError> {
    state
        .registry_config
        .collections
        .summaries()
        .map(Json)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

async fn get_collection(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, ApiError> {
    state
        .registry_config
        .collections
        .manifest(&newvolim_protocol::CollectionId(id))
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
        .map(Json)
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))
}

async fn refresh_collection_metadata(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<newvolim_protocol::CollectionManifest>, ApiError> {
    let catalog = state.registry_config.collections.clone();
    scoped_blocking(move || {
        catalog.refresh_image_metadata(&newvolim_protocol::CollectionId(id), |dataset| {
            let root = state
                .resolve_dataset(dataset)
                .map_err(|(_, message)| message)?;
            let image_group = resolved_image_group(&root)?;
            let snapshot = blockflow::image_metadata::read_image_metadata(&image_group)
                .map_err(|error| error.to_string())?;
            Ok((
                snapshot.revision,
                protocol_metadata_document(snapshot.document).properties,
            ))
        })
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?
    .map(Json)
    .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EmbeddingLimitQuery {
    #[serde(default = "default_collection_sample_limit")]
    limit: u32,
}

const fn default_collection_sample_limit() -> u32 {
    50_000
}

async fn get_collection_embedding(
    State(state): State<AppState>,
    AxumPath((id, embedding_id)): AxumPath<(String, String)>,
    Query(query): Query<EmbeddingLimitQuery>,
) -> Result<Json<newvolim_protocol::EmbeddingSample>, ApiError> {
    let catalog = state.registry_config.collections.clone();
    scoped_blocking(move || {
        catalog.embedding_sample(
            &newvolim_protocol::CollectionId(id),
            &newvolim_protocol::EmbeddingId(embedding_id),
            query.limit,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "embedding query task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?
    .map(Json)
    .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))
}

async fn query_collection_embedding(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<newvolim_protocol::CollectionEmbeddingQuery>,
) -> Result<Json<newvolim_protocol::EmbeddingSample>, ApiError> {
    let catalog = state.registry_config.collections.clone();
    scoped_blocking(move || catalog.embedding(&newvolim_protocol::CollectionId(id), &request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "collection query task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?
        .map(Json)
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))
}

async fn query_collection_histogram(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<newvolim_protocol::CollectionHistogramRequest>,
) -> Result<Json<newvolim_protocol::CollectionHistogram>, ApiError> {
    let catalog = state.registry_config.collections.clone();
    scoped_blocking(move || catalog.histogram(&newvolim_protocol::CollectionId(id), &request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "histogram query task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?
        .map(Json)
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))
}

async fn lookup_collection_objects(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<newvolim_protocol::ObservationLookupRequest>,
) -> Result<Json<Vec<newvolim_protocol::LocatedObject>>, ApiError> {
    if request.objects.len() > 1_000 {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "at most 1000 objects may be resolved at once".into(),
        ));
    }
    let catalog = state.registry_config.collections.clone();
    let roots = request
        .objects
        .iter()
        .map(|object| {
            state
                .resolve_features(&object.dataset_id.0)
                .map(|root| (object.clone(), root))
        })
        .collect::<Result<Vec<_>, _>>()?;
    scoped_blocking(move || {
        let id = newvolim_protocol::CollectionId(id);
        roots
            .into_iter()
            .map(|(object, root)| {
                let mut located = catalog
                    .lookup(&id, &object)?
                    .ok_or_else(|| format!("object {} was not found", object.object_id))?;
                located.stale = object_table_revision(&root, &object.table_id.0)
                    .map(|revision| revision != located.source_revision)
                    .unwrap_or(true);
                Ok(located)
            })
            .collect::<Result<Vec<_>, String>>()
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object lookup task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CollectionObjectCropQuery {
    collection_created_at_ms: u64,
    dataset_id: String,
    table_id: String,
    identity_domain: String,
    object_id: u64,
    source_revision: String,
    #[serde(default)]
    timepoint: Option<u32>,
    #[serde(default = "default_collection_crop_side")]
    side: u32,
    #[serde(default)]
    contrast_low: f64,
    #[serde(default = "default_collection_contrast_high")]
    contrast_high: f64,
    #[serde(default)]
    invert: bool,
}

const fn default_collection_crop_side() -> u32 {
    768
}

const fn default_collection_contrast_high() -> f64 {
    1.0
}

async fn get_collection_object_crop(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<CollectionObjectCropQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let collection_id = newvolim_protocol::CollectionId(id);
    let object = newvolim_protocol::ObjectRef {
        dataset_id: newvolim_protocol::DatasetId(query.dataset_id),
        table_id: newvolim_protocol::ObjectTableId(query.table_id),
        identity_domain: newvolim_protocol::IdentityDomain(query.identity_domain),
        object_id: query.object_id,
        timepoint: query.timepoint,
    };
    let catalog = state.registry_config.collections.clone();
    let located = catalog
        .locate(&collection_id, &object)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))?;
    if located.source_revision != query.source_revision {
        return Err((
            StatusCode::CONFLICT,
            "the collection changed after this crop was requested; select the object again".into(),
        ));
    }
    let manifest = catalog
        .manifest(&collection_id)
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?
        .ok_or((StatusCode::NOT_FOUND, "collection not found".into()))?;
    if manifest.provenance.created_at_ms != query.collection_created_at_ms {
        return Err((
            StatusCode::CONFLICT,
            "the collection changed after this crop was requested; reload the collection".into(),
        ));
    }
    let source = manifest
        .sources
        .iter()
        .find(|source| {
            source.dataset_id == object.dataset_id
                && source.table_id == object.table_id
                && source.identity_domain == object.identity_domain
        })
        .cloned()
        .ok_or((
            StatusCode::BAD_REQUEST,
            "object source is not in collection".into(),
        ))?;
    let dataset = object.dataset_id.0.clone();
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let side = query.side.clamp(128, 2048);
    if !query.contrast_low.is_finite()
        || !query.contrast_high.is_finite()
        || query.contrast_low < 0.0
        || query.contrast_high > 1.0
        || query.contrast_low >= query.contrast_high
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "crop contrast must be an increasing range inside [0, 1]".into(),
        ));
    }
    let contrast = [query.contrast_low, query.contrast_high];
    let invert = query.invert;
    let png = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_collection_display_recipe(&mut session, &manifest, &object.dataset_id)?;
        if let Some(timepoint) = object.timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        let mut locator = located.locator;
        let (spacing, _) = session
            .spatial_calibration()
            .map_err(|error| error.to_string())?;
        if source.locator_space == newvolim_protocol::LocatorCoordinateSpace::Physical {
            for axis in 0..3 {
                locator.centroid_xyz[axis] /= spacing[axis];
                locator.bounds_min_xyz[axis] /= spacing[axis];
                locator.bounds_max_xyz[axis] /= spacing[axis];
            }
        }
        let recipe = collection_display_recipe(&manifest, &object.dataset_id);
        let crop_policy = recipe.map(|recipe| recipe.crop.clone()).unwrap_or_default();
        let minimum_width =
            crop_policy.minimum_padding_physical * 2.0 / spacing[0].max(f64::EPSILON);
        let minimum_height =
            crop_policy.minimum_padding_physical * 2.0 / spacing[1].max(f64::EPSILON);
        let center = locator.centroid_xyz;
        let width = (locator.bounds_max_xyz[0] - locator.bounds_min_xyz[0])
            .max(1.0)
            .mul_add(crop_policy.bounds_multiplier, 0.0)
            .max(minimum_width);
        let height = (locator.bounds_max_xyz[1] - locator.bounds_min_xyz[1])
            .max(1.0)
            .mul_add(crop_policy.bounds_multiplier, 0.0)
            .max(minimum_height);
        let extent = width.max(height);
        let bounds = [
            center[0] - extent * 0.5,
            center[1] - extent * 0.5,
            center[0] + extent * 0.5,
            center[1] + extent * 0.5,
        ];
        let z = center[2].round().clamp(0.0, u32::MAX as f64) as u32;
        let crop = auto_contrast_collection_crop(&mut session, z, bounds, side, contrast, invert)?;
        let frame = palace_png::RgbaFrame::new(crop.width, crop.height, crop.rgba)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(palace_png::encode_rgba(&frame))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "collection crop task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        png,
    ))
}

/// Estimate each visible channel's local intensity range from an isolated probe render, then
/// render the crop again from source data. The probe is only a range estimate: the final pass
/// retains the source precision instead of stretching an already quantized PNG in the browser.
/// A probe through a window much wider than the data (e.g. a uint16 dtype-range window over
/// values in the hundreds) has only a few 8-bit levels, so the probe repeats through the
/// narrowed window until the estimate spans most of its levels.
fn auto_contrast_collection_crop(
    session: &mut LocalSession,
    z: u32,
    bounds: [f64; 4],
    side: u32,
    contrast: [f64; 2],
    invert: bool,
) -> Result<newvolim_portable::routes::PortableXyCrop, String> {
    let Some(layer) = session.layer_channels().into_iter().next() else {
        return Err("source dataset has no image layer".into());
    };
    for channel in layer.channels.iter().filter(|channel| channel.enabled) {
        let mut probe = session.clone();
        for candidate in &layer.channels {
            probe
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    candidate.source_index,
                    ChannelStateInput {
                        enabled: candidate.source_index == channel.source_index,
                        color_srgb: [255, 255, 255],
                        window_start: candidate.window_start,
                        window_end: candidate.window_end,
                        opacity: 1.0,
                        inverted: false,
                    }
                    .into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
        let mut probe_window = [channel.window_start, channel.window_end];
        let mut estimate = probe_window;
        for _ in 0..4 {
            let probe_crop = portable_xy_crop_rgba(&probe, z, bounds, side)?;
            let Some(fractions) = probe_fractions(&probe_crop.rgba) else {
                break;
            };
            let span = probe_window[1] - probe_window[0];
            estimate = [
                probe_window[0] + fractions[0] * span,
                probe_window[0] + fractions[1] * span,
            ];
            if fractions[1] - fractions[0] >= 0.5 || estimate[1] <= estimate[0] {
                break;
            }
            // widen the narrowed window by one probe level each side so the next
            // percentiles are not clipped at its ends
            let level = span / 255.0;
            probe_window = [estimate[0] - level, estimate[1] + level];
            probe
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel.source_index,
                    ChannelStateInput {
                        enabled: true,
                        color_srgb: [255, 255, 255],
                        window_start: probe_window[0],
                        window_end: probe_window[1],
                        opacity: 1.0,
                        inverted: false,
                    }
                    .into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
        let estimate_span = estimate[1] - estimate[0];
        let window = [
            estimate[0] + contrast[0] * estimate_span,
            estimate[0] + contrast[1] * estimate_span,
        ];
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer.layer_id),
                channel.source_index,
                ChannelStateInput {
                    enabled: true,
                    color_srgb: channel.color_srgb,
                    window_start: window[0],
                    window_end: window[1],
                    opacity: channel.opacity,
                    inverted: channel.inverted ^ invert,
                }
                .into_state()?,
            )
            .map_err(|error| error.to_string())?;
    }
    portable_xy_crop_rgba(session, z, bounds, side)
}

/// The 1st and 99th percentile of a probe render's intensity (its alpha), as fractions of the
/// probe window; the full range when those are within one level. `None` for a flat probe.
fn probe_fractions(rgba: &[u8]) -> Option<[f64; 2]> {
    let mut alpha = rgba
        .chunks_exact(4)
        .map(|pixel| pixel[3])
        .collect::<Vec<_>>();
    if alpha.len() < 2 {
        return None;
    }
    alpha.sort_unstable();
    let percentile = |numerator: usize| {
        f64::from(alpha[alpha.len().saturating_sub(1) * numerator / 100]) / 255.0
    };
    let mut fractions = [percentile(1), percentile(99)];
    if fractions[1] - fractions[0] < 1.0 / 255.0 {
        fractions = [
            f64::from(alpha[0]) / 255.0,
            f64::from(*alpha.last().unwrap_or(&alpha[0])) / 255.0,
        ];
    }
    (fractions[1] > fractions[0]).then_some(fractions)
}

fn collection_display_recipe<'a>(
    manifest: &'a newvolim_protocol::CollectionManifest,
    dataset: &newvolim_protocol::DatasetId,
) -> Option<&'a newvolim_protocol::ImageDisplayRecipe> {
    let recipe_id = manifest
        .dataset_display_recipes
        .iter()
        .find(|binding| &binding.dataset_id == dataset)?
        .recipe_id
        .clone();
    manifest
        .display_recipes
        .iter()
        .find(|recipe| recipe.id == recipe_id)
}

fn apply_collection_display_recipe(
    session: &mut LocalSession,
    manifest: &newvolim_protocol::CollectionManifest,
    dataset: &newvolim_protocol::DatasetId,
) -> Result<(), String> {
    let Some(recipe) = collection_display_recipe(manifest, dataset) else {
        return Ok(());
    };
    let Some(layer) = session.layer_channels().into_iter().next() else {
        return Err("source dataset has no image layer".into());
    };
    for channel in layer.channels {
        let matched = recipe.channels.iter().find(|candidate| {
            candidate.channel_id.as_deref() == Some(&channel.source_index.to_string())
                || channel.label.as_ref().is_some_and(|label| {
                    candidate
                        .channel_name
                        .iter()
                        .chain(&candidate.fallback_names)
                        .any(|name| name.eq_ignore_ascii_case(label))
                })
        });
        let state = if let Some(candidate) = matched {
            let window = candidate
                .window
                .unwrap_or([channel.window_start, channel.window_end]);
            ChannelStateInput {
                enabled: candidate.visible,
                color_srgb: candidate.color,
                window_start: window[0],
                window_end: window[1],
                opacity: channel.opacity,
                inverted: candidate.inverted,
            }
        } else {
            ChannelStateInput {
                enabled: recipe.channels.is_empty() && channel.enabled,
                color_srgb: channel.color_srgb,
                window_start: channel.window_start,
                window_end: channel.window_end,
                opacity: channel.opacity,
                inverted: channel.inverted,
            }
        };
        session
            .set_channel_state(
                newvolim_scene::LayerId(layer.layer_id),
                channel.source_index,
                state.into_state()?,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

async fn rescan_collections(
    State(state): State<AppState>,
) -> Result<Json<Vec<newvolim_protocol::CollectionSummary>>, ApiError> {
    let catalog = state.registry_config.collections.clone();
    let roots = state.registry_config.analysis_roots.clone();
    scoped_blocking(move || {
        catalog.replace_from_roots(&roots)?;
        catalog.summaries()
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "collection rescan task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))
}

const XY_TILE_EDGE: u32 = 512;
const MAX_PROFILE_SAMPLES: usize = 1024;

async fn dataset_features(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<feature_store::FeatureManifest>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.manifest(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "feature discovery task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_label_tile(
    State(state): State<AppState>,
    AxumPath((dataset, label, level, tile_x, tile_y)): AxumPath<(String, String, usize, u32, u32)>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    features
        .validate_identity_generation(
            &root,
            &label,
            query.color_domain.as_ref(),
            query.identity_generation.as_deref(),
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    let highlight_gate = query
        .highlight_gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid highlight gate: {error}"),
            )
        })?;
    let selected_entity = query
        .selected_entity
        .as_deref()
        .map(serde_json::from_str::<ngff_label_map::EntityKey>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid selected entity: {error}"),
            )
        })?;
    let png = scoped_blocking(move || {
        features.label_tile_at(
            &root,
            &label,
            level,
            tile_x,
            tile_y,
            XY_TILE_EDGE,
            query.outline,
            query.fragments,
            query.selected,
            selected_entity.as_ref(),
            query.opacity,
            query.z,
            query.t,
            query
                .table
                .as_deref()
                .zip(query.column)
                .zip(query.min.zip(query.max))
                .map(|((table, column), range)| (table, column, [range.0, range.1])),
            query.objects.as_deref().map(|objects| {
                (
                    objects,
                    query.toggled_only,
                    gate.as_ref(),
                    highlight_gate.as_ref(),
                )
            }),
            query.color_domain.as_ref(),
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

async fn dataset_label_plane_tile(
    State(state): State<AppState>,
    AxumPath((dataset, label, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        String,
        usize,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    features
        .validate_identity_generation(
            &root,
            &label,
            query.color_domain.as_ref(),
            query.identity_generation.as_deref(),
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    let highlight_gate = query
        .highlight_gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid highlight gate: {error}"),
            )
        })?;
    let selected_entity = query
        .selected_entity
        .as_deref()
        .map(serde_json::from_str::<ngff_label_map::EntityKey>)
        .transpose()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid selected entity: {error}"),
            )
        })?;
    let png = scoped_blocking(move || {
        features.label_plane_tile_at(
            &root,
            &label,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.outline,
            query.fragments,
            query.selected,
            selected_entity.as_ref(),
            query.opacity,
            query.t,
            query
                .table
                .as_deref()
                .zip(query.column)
                .zip(query.min.zip(query.max))
                .map(|((table, column), range)| (table, column, [range.0, range.1])),
            query.objects.as_deref().map(|objects| {
                (
                    objects,
                    query.toggled_only,
                    gate.as_ref(),
                    highlight_gate.as_ref(),
                )
            }),
            query.color_domain.as_ref(),
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label tile task failed".into(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

async fn dataset_label_plane_ids(
    State(state): State<AppState>,
    AxumPath((dataset, label, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        String,
        usize,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<LabelTileQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let started = Instant::now();
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    features
        .validate_identity_generation(
            &root,
            &label,
            query.color_domain.as_ref(),
            query.identity_generation.as_deref(),
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
    let tile = scoped_blocking(move || {
        features.label_plane_id_tile_at(
            &root,
            &label,
            plane,
            level,
            cut,
            tile_u,
            tile_v,
            XY_TILE_EDGE,
            query.t,
            query.color_domain.as_ref(),
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "raw label tile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let encode_started = Instant::now();
    let bytes = tile
        .encode()
        .map_err(|message| (StatusCode::INTERNAL_SERVER_ERROR, message))?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1_000.0;
    let server_timing = HeaderValue::try_from(format!(
        "source;dur={source_ms:.3}, encode;dur={encode_ms:.3}"
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode label timing header".to_owned(),
        )
    })?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (HeaderName::from_static("server-timing"), server_timing),
        ],
        bytes,
    ))
}

#[derive(Deserialize)]
struct LabelValueQuery {
    x: u32,
    y: u32,
    #[serde(default)]
    z: u32,
    #[serde(default)]
    t: u32,
}

async fn dataset_label_value(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Query(query): Query<LabelValueQuery>,
) -> Result<Json<feature_store::LabelInspection>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || {
        features.inspect_label_at(&root, &label, query.x, query.y, query.z, query.t)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "label inspection task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_objects(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<ObjectsQuery>,
) -> Result<Json<feature_store::ObjectQueryResult>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    scoped_blocking(move || {
        features.query_objects_filtered(
            &root,
            &objects,
            bounds,
            query.max.clamp(1, 100_000),
            query.toggled_only,
            gate.as_ref(),
            query.include_values,
            query.t,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "object query task failed".into(),
        )
    })?
    .map(Json)
    .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// Run a feature-store call for a dataset's feature root on the blocking pool, answering its
/// error as `400 Bad Request` (or `404` when `not_found`).
async fn tracking_call<T, F>(
    state: AppState,
    dataset: String,
    not_found: bool,
    call: F,
) -> Result<Json<T>, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&FeatureStore, &Path) -> Result<T, String> + Send + 'static,
{
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || call(&features, &root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "tracking task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            (
                if not_found {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                },
                message,
            )
        })
}

async fn dataset_tracking_track(
    State(state): State<AppState>,
    AxumPath((dataset, objects, track)): AxumPath<(String, String, u64)>,
) -> Result<Json<tracking::TrackDetail>, ApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking_track(root, &objects, track)
    })
    .await
}

async fn mutate_dataset_tracking(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::TrackingEditRequest>,
) -> Result<Json<newvolim_protocol::TrackingEditResponse>, ApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.mutate_tracking_identity(root, &objects, request)
    })
    .await
}

async fn dataset_tracking_lineage(
    State(state): State<AppState>,
    AxumPath((dataset, objects, track)): AxumPath<(String, String, u64)>,
    Query(query): Query<newvolim_protocol::TrackingLineageQuery>,
) -> Result<Json<tracking::LineageResponse>, ApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking_lineage(root, &objects, track, query.up, query.down)
    })
    .await
}

async fn dataset_lineage_annotations(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
) -> Result<Json<newvolim_protocol::LineageAnnotationSnapshot>, ApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.lineage_annotations(root, &objects)
    })
    .await
}

async fn mutate_dataset_lineage_annotations(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LineageAnnotationMutation>,
) -> Result<Json<newvolim_protocol::LineageAnnotationSnapshot>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_lineage_annotations(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "lineage annotation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.starts_with("revision conflict:") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

async fn dataset_tracking_overview(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingOverviewQuery>,
) -> Result<Json<Vec<tracking::LineageComponent>>, ApiError> {
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_overview(
            root,
            &objects,
            query.min_branches,
            query.bubbles,
            query.bubble_frames,
            query.limit.min(2_000),
        )
    })
    .await
}

async fn dataset_tracking_resolve(
    State(state): State<AppState>,
    AxumPath((dataset, objects, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<tracking::Resolved>, ApiError> {
    tracking_call(state, dataset, true, move |features, root| {
        features.tracking_resolve(root, &objects, id)
    })
    .await
}

fn parse_ids(list: &str) -> Result<Vec<u64>, String> {
    list.split(',')
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .map_err(|_| format!("bad track id {part}"))
        })
        .collect()
}

async fn dataset_tracking_trails(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingTrailsQuery>,
) -> Result<Json<tracking::TrailsResponse>, ApiError> {
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let only = query
        .tracks
        .as_deref()
        .map(parse_ids)
        .transpose()
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_trails(
            root,
            &objects,
            query.t,
            query.back.min(10_000),
            query.forward.min(10_000),
            bounds,
            query.drift,
            query.max.clamp(1, 20_000),
            only.as_deref(),
            query.any_time,
        )
    })
    .await
}

async fn dataset_tracking_series(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingSeriesQuery>,
) -> Result<Json<Vec<tracking::TrackSeries>>, ApiError> {
    let tracks = parse_ids(&query.tracks).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if tracks.len() > 2_000 {
        return Err((
            StatusCode::BAD_REQUEST,
            "at most 2000 tracks per series request".into(),
        ));
    }
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_series(root, &objects, &tracks, &query.column)
    })
    .await
}

async fn dataset_tracking_series_batch(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(query): Json<newvolim_protocol::TrackingSeriesBatchRequest>,
) -> Result<Json<Vec<feature_store::FeatureSeries>>, ApiError> {
    if query.tracks.len() > 2_000 || query.columns.len() > 8 {
        return Err((
            StatusCode::BAD_REQUEST,
            "at most 2000 tracks and 8 features per request".into(),
        ));
    }
    tracking_call(state, dataset, false, move |features, root| {
        query
            .columns
            .iter()
            .map(|column| {
                Ok(feature_store::FeatureSeries {
                    column: column.clone(),
                    lines: features.tracking_series(root, &objects, &query.tracks, column)?,
                })
            })
            .collect()
    })
    .await
}

async fn dataset_tracking_band(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Query(query): Query<newvolim_protocol::TrackingBandQuery>,
) -> Result<Json<tracking::BandResponse>, ApiError> {
    let bounds = [
        query.x0.min(query.x1),
        query.x0.max(query.x1),
        query.y0.min(query.y1),
        query.y0.max(query.y1),
        query.z0.unwrap_or(f64::NEG_INFINITY),
        query.z1.unwrap_or(f64::INFINITY),
    ];
    let gate = query
        .gate
        .as_deref()
        .map(serde_json::from_str::<feature_store::GateDefinition>)
        .transpose()
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid gate: {error}")))?;
    tracking_call(state, dataset, false, move |features, root| {
        features.tracking_band(
            root,
            &objects,
            &query.column,
            query.t,
            bounds,
            gate.as_ref(),
            query.lines.min(500),
        )
    })
    .await
}

async fn dataset_object_row(
    State(state): State<AppState>,
    AxumPath((dataset, objects, row)): AxumPath<(String, String, usize)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.inspect_object(&root, &objects, row))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object inspection task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_object_item(
    State(state): State<AppState>,
    AxumPath((dataset, objects, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.inspect_object_id(&root, &objects, id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object inspection task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::NOT_FOUND, message))
}

async fn dataset_object_review(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.review_summary(&root, &objects))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_label_review(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.label_review_summary(&root, &label))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_label_review_item(
    State(state): State<AppState>,
    AxumPath((dataset, label, id)): AxumPath<(String, String, u64)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.label_review_item(&root, &label, id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review item task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn mutate_dataset_label_review(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_label_review(&root, &label, mutation))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label review mutation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

/// `GET .../labels/{label}/segment-map`: the fragment -> segment map's revision and undo state.
async fn dataset_segment_map(
    State(state): State<AppState>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::SegmentMapStatus>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.segment_map_status(&root, &label))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

/// A segment map edit's error: 409 when the caller's revision is stale.
fn segment_map_error(message: String) -> (StatusCode, String) {
    let status = if message.contains("revision conflict") {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, message)
}

/// `POST .../labels/{label}/segment-map/merge`: merge segments `a` and `b`.
async fn merge_dataset_segments(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentMergeRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.merge_segments(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment merge task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/undo`: undo the latest live map edit.
async fn undo_dataset_segment_map(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentUndoRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.undo_segment_map(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map undo task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/redo`: re-apply the latest undone map edit.
async fn redo_dataset_segment_map(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentUndoRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.redo_segment_map(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment map redo task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/split`: split a segment between seed sets A and B
/// along the minimum cut of the label's region graph; side B gets a new segment id.
async fn split_dataset_segment(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentSplitRequest>,
) -> Result<Json<feature_store::SegmentSplitResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.split_segment(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment split task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `POST .../labels/{label}/segment-map/detach`: move one fragment into a new segment.
async fn detach_dataset_fragment(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::SegmentDetachRequest>,
) -> Result<Json<feature_store::SegmentMapEditResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.detach_fragment(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "fragment detach task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// One pick-and-paint drag against a fragment/supervoxel label layer. The target identity is
/// frozen from pointer-down and every touched fragment is committed as one map revision.
async fn paint_dataset_label(
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
    AxumPath((dataset, label)): AxumPath<(String, String)>,
    Json(request): Json<newvolim_protocol::LabelPaintRequest>,
) -> Result<Json<newvolim_protocol::LabelPaintResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let author = identity.map(|Extension(identity)| identity.0);
    scoped_blocking(move || features.paint_fragments(&root, &label, request, author))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "label paint task failed".into(),
            )
        })?
        .map(Json)
        .map_err(segment_map_error)
}

/// `GET .../labels/{label}/segment-map/segments/{segment}`: a segment's fragments.
async fn dataset_segment_info(
    State(state): State<AppState>,
    AxumPath((dataset, label, segment)): AxumPath<(String, String, u64)>,
) -> Result<Json<feature_store::SegmentInfo>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.segment_info(&root, &label, segment))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segment info task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn mutate_dataset_object_review(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(mutation): Json<newvolim_protocol::ReviewMutation>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_review(&root, &objects, mutation))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "review mutation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision conflict")
                || message.contains("stale")
                || message.contains("expired")
            {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

async fn dataset_object_gate_plot(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::GatePlotRequest>,
) -> Result<Json<feature_store::GatePlotResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.gate_plot(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate plot task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_object_gate_evaluate(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::GateEvaluateRequest>,
) -> Result<Json<feature_store::GateEvaluateResponse>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.evaluate_gate(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate evaluation task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_object_export(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(request): Json<feature_store::ExportRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    let filename = format!("{}-objects.csv", objects.replace(['\"', '\\'], "_"));
    let bytes = scoped_blocking(move || features.export_objects(&root, &objects, request))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "object export task failed".into(),
            )
        })?
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?,
    );
    Ok((headers, bytes))
}

async fn mutate_dataset_object_review_from_gate(
    State(state): State<AppState>,
    AxumPath((dataset, objects)): AxumPath<(String, String)>,
    Json(mutation): Json<feature_store::GateReviewMutation>,
) -> Result<Json<feature_store::ReviewSummary>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.mutate_review_from_gate(&root, &objects, mutation))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "gate review task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| {
            let status = if message.contains("revision conflict")
                || message.contains("stale")
                || message.contains("expired")
            {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, message)
        })
}

async fn trash_dataset_segmentation(
    State(state): State<AppState>,
    AxumPath((dataset, name)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::TrashEntry>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash_segmentation(&root, &name))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation trash task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn dataset_segmentation_trash(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
) -> Result<Json<Vec<feature_store::TrashEntry>>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.trash_entries(&root))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation trash listing failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

async fn restore_dataset_segmentation(
    State(state): State<AppState>,
    AxumPath((dataset, id)): AxumPath<(String, String)>,
) -> Result<Json<feature_store::TrashEntry>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.restore_segmentation(&root, &id))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "segmentation restore task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

#[derive(Deserialize)]
struct RegionQuery {
    label: String,
    objects: String,
}
async fn dataset_region_counts(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<RegionQuery>,
) -> Result<Json<Vec<feature_store::RegionCount>>, ApiError> {
    let root = state.resolve_features(&dataset)?;
    let features = state.features.clone();
    scoped_blocking(move || features.region_counts(&root, &query.label, &query.objects))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "region count task failed".into(),
            )
        })?
        .map(Json)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))
}

#[derive(Default, Deserialize)]
struct XyTileQuery {
    windows: Option<String>,
    /// Source pixels along one side of a square tile. Smaller source tiles avoid decoding and
    /// encoding mostly off-screen pixels after level zero has been magnified substantially.
    /// Restricting this to a small stable set keeps cache identities predictable.
    #[serde(default)]
    edge: Option<u32>,
    /// Metadata revision and complete display recipe make a tile URL immutable. Both are
    /// optional only for compatibility with older clients during the protocol transition.
    revision: Option<String>,
    recipe: Option<String>,
    /// The source timepoint is part of the immutable tile address. It must not be inferred from
    /// mutable dataset session settings because another tab or a delayed settings request can
    /// otherwise make the same URL return different pixels.
    #[serde(default)]
    t: Option<u32>,
}

fn requested_tile_edge(query: &XyTileQuery) -> Result<u32, (StatusCode, String)> {
    let edge = query.edge.unwrap_or(XY_TILE_EDGE);
    if matches!(edge, 64 | 128 | 256 | 512) {
        Ok(edge)
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            "tile edge must be one of 64, 128, 256, or 512".to_owned(),
        ))
    }
}

fn apply_tile_recipe(session: &mut LocalSession, encoded: Option<&str>) -> Result<(), String> {
    let Some(encoded) = encoded.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let recipe: TileDisplayRecipe = serde_json::from_str(encoded)
        .map_err(|error| format!("invalid tile display recipe: {error}"))?;
    let requested_order = recipe.layers.iter().map(|l| l.layer_id).collect::<Vec<_>>();
    for layer in recipe.layers {
        if let Some(revision) = layer.source_revision.as_deref() {
            let source = session
                .layer_channels()
                .into_iter()
                .find(|s| s.layer_id == layer.layer_id)
                .ok_or("tile source is absent")?;
            if source.source_revision != revision {
                return Err("tile source revision changed".into());
            }
        }
        if let Some(pose) = layer.placement {
            session
                .set_image_layer_placement(newvolim_scene::LayerId(layer.layer_id), pose)
                .map_err(|e| e.to_string())?;
        }
        session
            .set_layer_visible(newvolim_scene::LayerId(layer.layer_id), layer.visible)
            .map_err(|error| error.to_string())?;
        for channel in layer.channels {
            session
                .set_channel_state(
                    newvolim_scene::LayerId(layer.layer_id),
                    channel.source_index,
                    channel.state.into_state()?,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    if requested_order.len() == session.layer_channels().len() {
        let unique = requested_order.iter().copied().collect::<HashSet<_>>();
        if unique.len() != requested_order.len() {
            return Err("image recipe contains duplicate instances".into());
        }
        for (target, id) in requested_order.into_iter().enumerate() {
            for _ in 0..session.layer_channels().len() {
                let current = session
                    .layer_channels()
                    .iter()
                    .position(|l| l.layer_id == id)
                    .ok_or("recipe image is absent")?;
                if current == target {
                    break;
                }
                session
                    .move_image_layer(
                        newvolim_scene::LayerId(id),
                        if current > target { -1 } else { 1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

fn validate_tile_revision(
    sessions: &SessionStore,
    dataset: &str,
    root: &Path,
    requested: Option<&str>,
) -> Result<(), (StatusCode, String)> {
    let Some(requested) = requested else {
        return Ok(());
    };
    let current = sessions
        .revision_for(dataset, root)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if requested == current {
        Ok(())
    } else {
        Err((
            StatusCode::CONFLICT,
            "dataset image revision changed; refresh its descriptor".to_owned(),
        ))
    }
}

#[derive(Default, Deserialize)]
struct ThumbnailQuery {
    side: Option<u32>,
}

/// A whole-field miniature. Rendering is deliberately separate from plate metadata so opening
/// the file browser or plate layout never reads image chunks. The browser requests these images
/// lazily for visible wells and its HTTP cache reuses them across plate visits.
async fn dataset_thumbnail(
    State(state): State<AppState>,
    AxumPath(dataset): AxumPath<String>,
    Query(query): Query<ThumbnailQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let sessions = state.sessions.clone();
    let side = query.side.unwrap_or(144).clamp(48, 512);
    let png = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        let shape = session
            .summary()
            .voxel_shape_xyz
            .ok_or_else(|| "dataset has no spatial shape".to_owned())?;
        let z = u32::try_from(shape[2] / 2).unwrap_or(u32::MAX);
        let crop = portable_xy_crop_rgba(
            &session,
            z,
            [0.0, 0.0, shape[0] as f64, shape[1] as f64],
            side,
        )?;
        let frame = palace_png::RgbaFrame::new(crop.width, crop.height, crop.rgba)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(palace_png::encode_rgba(&frame))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "thumbnail task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        png,
    ))
}

fn parse_xy_tile_windows(encoded: Option<&str>) -> Result<Vec<(usize, [f64; 2])>, String> {
    let Some(encoded) = encoded.filter(|value| !value.is_empty()) else {
        return Ok(Vec::new());
    };
    encoded
        .split(',')
        .map(|entry| {
            let mut fields = entry.split(':');
            let channel = fields
                .next()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("invalid 2D channel window {entry:?}"))?;
            let start: f64 = fields
                .next()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("invalid 2D channel window {entry:?}"))?;
            let end: f64 = fields
                .next()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| format!("invalid 2D channel window {entry:?}"))?;
            if fields.next().is_some() || !start.is_finite() || !end.is_finite() || start >= end {
                return Err(format!("invalid 2D channel window {entry:?}"));
            }
            Ok((channel, [start, end]))
        })
        .collect()
}

async fn dataset_xy_tile(
    State(state): State<AppState>,
    AxumPath((dataset, level, tile_x, tile_y)): AxumPath<(String, u32, u32, u32)>,
    Query(query): Query<XyTileQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let tile_edge = requested_tile_edge(&query)?;
    let root = state.resolve_dataset(&dataset)?;
    let windows = parse_xy_tile_windows(query.windows.as_deref())
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let sessions = state.sessions.clone();
    validate_tile_revision(&sessions, &dataset, &root, query.revision.as_deref())?;
    let recipe = query.recipe;
    let timepoint = query.t;
    let png = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_tile_recipe(&mut session, recipe.as_deref())?;
        if let Some(timepoint) = timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        portable_xy_tile_png(&session, level, tile_x, tile_y, tile_edge, &windows)
            .map(|(png, _)| png)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "tile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

async fn dataset_plane_tile(
    State(state): State<AppState>,
    AxumPath((dataset, plane, level, cut, tile_u, tile_v)): AxumPath<(
        String,
        String,
        u32,
        u32,
        u32,
        u32,
    )>,
    Query(query): Query<XyTileQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let tile_edge = requested_tile_edge(&query)?;
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let windows = parse_xy_tile_windows(query.windows.as_deref())
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let sessions = state.sessions.clone();
    validate_tile_revision(&sessions, &dataset, &root, query.revision.as_deref())?;
    let recipe = query.recipe;
    let timepoint = query.t;
    let png = scoped_blocking(move || {
        let mut session = sessions.session_for(&dataset, &root)?;
        apply_tile_recipe(&mut session, recipe.as_deref())?;
        if let Some(timepoint) = timepoint {
            session
                .set_timepoint(timepoint)
                .map_err(|error| error.to_string())?;
        }
        portable_plane_tile_png(
            &session, plane, level, cut, tile_u, tile_v, tile_edge, &windows,
        )
        .map(|(png, _)| png)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "tile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=31536000, immutable"),
            ),
        ],
        png,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlaneProfileQuery {
    level: u32,
    u0: f64,
    v0: f64,
    u1: f64,
    v1: f64,
    cut: f64,
    channels: String,
}

fn parse_profile_channels(encoded: &str) -> Result<Vec<usize>, String> {
    let mut channels = encoded
        .split(',')
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<usize>()
                .map_err(|_| format!("invalid profile channel {value:?}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    channels.sort_unstable();
    channels.dedup();
    if channels.is_empty() {
        return Err("profile needs at least one channel".into());
    }
    Ok(channels)
}

async fn dataset_plane_profile(
    State(state): State<AppState>,
    AxumPath((dataset, plane)): AxumPath<(String, String)>,
    Query(query): Query<PlaneProfileQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let plane = OrthogonalPlane::from_route_token(&plane).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "plane must be xy, xz, or yz".to_owned(),
        )
    })?;
    let root = state.resolve_dataset(&dataset)?;
    let channels = parse_profile_channels(&query.channels)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let sessions = state.sessions.clone();
    let profile = scoped_blocking(move || {
        let session = sessions.session_for(&dataset, &root)?;
        portable_plane_line_profile(
            &session,
            plane,
            query.level,
            [query.u0, query.v0],
            [query.u1, query.v1],
            query.cut,
            &channels,
            MAX_PROFILE_SAMPLES,
        )
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "profile task failed".to_owned(),
        )
    })?
    .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(Json(profile))
}

/// Serve a configured dataset asset without exposing its local path. This is intentionally a
/// narrow byte transport: NGFF metadata interpretation and codec selection stay in the browser
/// client, while source authorization remains at the server boundary.
async fn read_zarr_asset(
    State(state): State<AppState>,
    AxumPath((dataset, asset)): AxumPath<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let root = state.resolve_dataset(&dataset)?;
    let path =
        zarr_asset_path(&root, &asset).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let metadata = std::fs::metadata(&path).map_err(|_| {
        (
            StatusCode::NOT_FOUND,
            "Zarr asset does not exist".to_owned(),
        )
    })?;
    if !metadata.is_file() {
        return Err((StatusCode::NOT_FOUND, "Zarr asset is not a file".to_owned()));
    }
    if metadata.len() > MAX_ZARR_ASSET_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Zarr asset exceeds {MAX_ZARR_ASSET_BYTES}-byte service limit"),
        ));
    }
    let bytes = scoped_blocking(move || std::fs::read(path))
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Zarr read task failed".to_owned(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::NOT_FOUND,
                "Zarr asset could not be read".to_owned(),
            )
        })?;
    let content_type = if asset.ends_with("zarr.json") {
        HeaderValue::from_static("application/json")
    } else {
        HeaderValue::from_static("application/octet-stream")
    };
    Ok(([(header::CONTENT_TYPE, content_type)], bytes))
}

fn parse_dataset_registry(
    entries: Vec<String>,
    directories: Vec<PathBuf>,
    output_roots: &[JobOutputRoot],
    policy: &LocalSourcePolicy,
) -> Result<HashMap<String, PathBuf>, Box<dyn std::error::Error>> {
    let mut datasets = HashMap::new();
    for entry in entries {
        let (name, path) = entry
            .split_once('=')
            .ok_or("--dataset must use NAME=PATH")?;
        if !is_dataset_name(name) {
            return Err(format!("invalid browser dataset name: {name}").into());
        }
        let path = policy.authorize(path)?;
        if datasets.insert(name.to_owned(), path).is_some() {
            return Err(format!("duplicate browser dataset name: {name}").into());
        }
    }
    let explicitly_registered = datasets.values().cloned().collect::<Vec<_>>();
    let mut scanned_directories = Vec::with_capacity(directories.len());
    for directory in directories {
        let directory = policy.authorize(directory)?;
        scanned_directories.push(directory.clone());
        let discovered = discover_datasets(&directory)?;
        for path in discovered {
            if explicitly_registered.contains(&path) {
                continue;
            }
            let name = discovered_dataset_name(&directory, &path);
            if let Some(previous) = datasets.insert(name.clone(), path.clone()) {
                return Err(format!(
                    "discovered dataset name `{name}` is ambiguous between {} and {}; use explicit --dataset aliases",
                    previous.display(),
                    path.display()
                )
                .into());
            }
        }
    }
    for output_root in output_roots {
        // A normal dataset root already discovers every output below it. Avoid a second recursive
        // walk when an output root is the same directory or one of its descendants.
        if scanned_directories
            .iter()
            .any(|directory| output_root.path.starts_with(directory))
        {
            continue;
        }
        for path in discover_datasets(&output_root.path)? {
            // Output roots are also scan roots so newly published datasets appear without a
            // server restart. They may overlap a normal --dataset-dir (including being the exact
            // same directory); retain the existing registry identity in that case instead of
            // exposing a second, output-root-prefixed alias for the same image.
            if datasets.values().any(|registered| registered == &path) {
                continue;
            }
            let relative = path.strip_prefix(&output_root.path).unwrap_or(&path);
            let relative_name = relative.to_string_lossy();
            let source = relative_name
                .strip_suffix(".ome.zarr")
                .or_else(|| relative_name.strip_suffix(".zarr"))
                .unwrap_or(&relative_name);
            let name = stable_dataset_name(&format!("{}/{source}", output_root.id));
            if let Some(previous) = datasets.insert(name.clone(), path.clone()) {
                return Err(format!(
                    "configured output dataset name `{name}` is ambiguous between {} and {}",
                    previous.display(),
                    path.display()
                )
                .into());
            }
        }
    }
    if datasets.is_empty() {
        return Err("configure at least one --dataset or --dataset-dir".into());
    }
    Ok(datasets)
}

fn unified_dataset_name(
    config: &RegistryConfig,
    source: &CatalogSourceConfig,
    path: &Path,
) -> String {
    let root = source.root.as_deref().unwrap_or(path);
    if let Some(output) = config
        .output_roots
        .iter()
        .find(|output| output.path == root && !config.directories.contains(&output.path))
    {
        let relative = path.strip_prefix(root).unwrap_or(path);
        let relative = relative.to_string_lossy();
        let relative = relative
            .strip_suffix(".ome.zarr")
            .or_else(|| relative.strip_suffix(".zarr"))
            .unwrap_or(&relative);
        stable_dataset_name(&format!("{}/{relative}", output.id))
    } else {
        discovered_dataset_name(root, path)
    }
}

fn build_incremental_registry(
    config: &RegistryConfig,
    full_audit: bool,
) -> Result<
    (
        HashMap<String, PathBuf>,
        HashMap<String, PathBuf>,
        PlateCatalog,
        Vec<PathBuf>,
    ),
    Box<dyn std::error::Error>,
> {
    let mut datasets =
        parse_dataset_registry(config.explicit.clone(), Vec::new(), &[], &config.policy).or_else(
            |error| {
                if config.explicit.is_empty() {
                    Ok(HashMap::new())
                } else {
                    Err(error)
                }
            },
        )?;
    let explicit_paths = datasets.values().cloned().collect::<HashSet<_>>();
    let mut overlays = HashMap::new();
    let mut plates = Vec::new();
    let mut manifests = Vec::new();
    let mut discovered_image_paths = HashSet::new();
    let mut source_results = Vec::new();
    for source in &config.sources {
        if source.root.is_none() {
            continue;
        }
        let discovered = discover_catalog_source(source, &config.catalog_index, full_audit)?;
        discovered_image_paths.extend(discovered.datasets.iter().cloned());
        source_results.push((source, discovered));
    }
    for (source, discovered) in &source_results {
        for path in &discovered.datasets {
            if explicit_paths.contains(path) || datasets.values().any(|value| value == path) {
                continue;
            }
            let name = unified_dataset_name(config, source, path);
            if let Some(previous) = datasets.insert(name.clone(), path.clone()) {
                return Err(format!(
                    "discovered dataset name `{name}` is ambiguous between {} and {}",
                    previous.display(),
                    path.display()
                )
                .into());
            }
        }
        plates.extend(discovered.plates.clone());
        manifests.extend(
            discovered
                .collection_manifests
                .iter()
                .filter(|path| {
                    config
                        .analysis_roots
                        .iter()
                        .any(|root| path.starts_with(root))
                })
                .cloned(),
        );
    }
    for (source, discovered) in source_results {
        for overlay in discovered.overlays {
            let image = match config.policy.authorize(&overlay.source) {
                Ok(image) => image,
                Err(error) => {
                    eprintln!(
                        "overlay {} refused: source {} is not authorized: {error}",
                        overlay.root.display(),
                        overlay.source.display()
                    );
                    continue;
                }
            };
            if !discovered_image_paths.contains(&image) && !declares_multiscales(&image)? {
                eprintln!(
                    "overlay {} refused: source {} is not an NGFF image",
                    overlay.root.display(),
                    image.display()
                );
                continue;
            }
            let name = unified_dataset_name(config, source, &overlay.root);
            if datasets.contains_key(&name) || overlays.contains_key(&name) {
                eprintln!(
                    "overlay {} refused: dataset name `{name}` is taken",
                    overlay.root.display()
                );
                continue;
            }
            datasets.insert(name.clone(), image);
            overlays.insert(name, overlay.root);
        }
    }
    // Analysis roots may be outside every image source. Walk those roots with the same scanner,
    // but retain only collection manifests.
    for (index, root) in config.analysis_roots.iter().enumerate() {
        if config
            .sources
            .iter()
            .filter_map(|source| source.root.as_ref())
            .any(|source| root.starts_with(source))
        {
            continue;
        }
        let source = CatalogSourceConfig {
            id: format!("analysis-{index}"),
            display_name: "Analysis".into(),
            root: Some(root.clone()),
            writable: false,
        };
        manifests.extend(
            discover_catalog_source(&source, &config.catalog_index, full_audit)?
                .collection_manifests,
        );
    }
    plates.sort_by(|left, right| left.summary.path.cmp(&right.summary.path));
    plates.dedup_by(|left, right| left.directory == right.directory);
    manifests.sort_unstable();
    manifests.dedup();
    if datasets.is_empty() {
        return Err("configure at least one --dataset or catalog source".into());
    }
    Ok((
        datasets,
        overlays,
        PlateCatalog { records: plates },
        manifests,
    ))
}

fn catalog_source_display_name(id: &str) -> String {
    let words = id.replace(['-', '_'], " ");
    let mut chars = words.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_else(|| "Datasets".to_owned())
}

fn unique_catalog_source_id(
    preferred: &str,
    existing: &[CatalogSourceConfig],
    root: &Path,
) -> String {
    let base = stable_dataset_name(preferred);
    if !existing.iter().any(|source| source.id == base) {
        return base;
    }
    let mut digest = Sha256::new();
    digest.update(root.to_string_lossy().as_bytes());
    let digest = format!("{:x}", digest.finalize());
    format!("{base}-{}", &digest[..8])
}

fn parse_catalog_sources(
    named: &[String],
    legacy: &[PathBuf],
    policy: &LocalSourcePolicy,
) -> Result<Vec<CatalogSourceConfig>, Box<dyn std::error::Error>> {
    let mut sources = Vec::with_capacity(named.len() + legacy.len());
    for entry in named {
        let (id, raw_path) = entry
            .split_once('=')
            .ok_or("--catalog-source must use ID=DIR")?;
        if !is_dataset_name(id) {
            return Err(format!("invalid catalog source ID: {id}").into());
        }
        if sources
            .iter()
            .any(|source: &CatalogSourceConfig| source.id == id)
        {
            return Err(format!("duplicate catalog source ID: {id}").into());
        }
        let root = policy.authorize(raw_path)?;
        if !root.is_dir() {
            return Err(format!("catalog source is not a directory: {}", root.display()).into());
        }
        sources.push(CatalogSourceConfig {
            id: id.to_owned(),
            display_name: catalog_source_display_name(id),
            root: Some(root),
            writable: true,
        });
    }
    for raw_path in legacy {
        let root = policy.authorize(raw_path)?;
        if sources
            .iter()
            .any(|source| source.root.as_ref() == Some(&root))
        {
            continue;
        }
        let leaf = root
            .file_name()
            .and_then(|part| part.to_str())
            .filter(|part| !part.is_empty())
            .unwrap_or("datasets");
        let id = unique_catalog_source_id(leaf, &sources, &root);
        sources.push(CatalogSourceConfig {
            display_name: catalog_source_display_name(leaf),
            id,
            root: Some(root),
            writable: true,
        });
    }
    Ok(sources)
}

fn catalog_source_for_path<'a>(
    path: &Path,
    sources: &'a [CatalogSourceConfig],
) -> Option<&'a CatalogSourceConfig> {
    sources
        .iter()
        .filter(|source| {
            source
                .root
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
        })
        .max_by_key(|source| {
            source
                .root
                .as_ref()
                .map_or(0, |root| root.components().count())
        })
        .or_else(|| sources.iter().find(|source| source.root.is_none()))
}

fn parse_job_output_roots(
    entries: &[String],
    policy: &LocalSourcePolicy,
    allow_symlinks: bool,
) -> Result<Vec<JobOutputRoot>, Box<dyn std::error::Error>> {
    let mut roots = Vec::with_capacity(entries.len());
    let mut ids = std::collections::HashSet::new();
    for entry in entries {
        let (id, raw_path) = entry
            .split_once('=')
            .ok_or("--job-output-root must use ID=DIR")?;
        if !is_dataset_name(id) {
            return Err(format!("invalid job output root ID: {id}").into());
        }
        if !ids.insert(id.to_owned()) {
            return Err(format!("duplicate job output root ID: {id}").into());
        }
        let path = policy.authorize(raw_path)?;
        if !path.is_dir() {
            return Err(format!("job output root is not a directory: {}", path.display()).into());
        }
        roots.push(JobOutputRoot {
            id: id.to_owned(),
            path,
            allow_symlinks,
        });
    }
    Ok(roots)
}

/// Everything discoverable during one filesystem pass. Paths, rather than browser IDs, are
/// cached so naming and authorization remain deterministic when configuration changes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct UnifiedCatalogDiscovery {
    datasets: Vec<PathBuf>,
    overlays: Vec<DiscoveredOverlay>,
    plates: Vec<PlateRecord>,
    collection_manifests: Vec<PathBuf>,
}

impl UnifiedCatalogDiscovery {
    fn append(&mut self, mut other: Self) {
        self.datasets.append(&mut other.datasets);
        self.overlays.append(&mut other.overlays);
        self.plates.append(&mut other.plates);
        self.collection_manifests
            .append(&mut other.collection_manifests);
    }

    fn sort(&mut self) {
        self.datasets.sort_unstable();
        self.datasets.dedup();
        self.overlays.sort_unstable_by(|a, b| a.root.cmp(&b.root));
        self.overlays.dedup_by(|a, b| a.root == b.root);
        self.plates
            .sort_by(|a, b| a.summary.path.cmp(&b.summary.path));
        self.plates.dedup_by(|a, b| a.directory == b.directory);
        self.collection_manifests.sort_unstable();
        self.collection_manifests.dedup();
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct DiscoveredOverlay {
    root: PathBuf,
    source: PathBuf,
}

#[derive(Debug)]
struct GroupFacts {
    attributes: serde_json::Value,
    node_type: Option<String>,
}

/// The single authority for classifying a filesystem node during full scans, incremental scans
/// and publication discovery.  Classification deliberately reads metadata once: callers must not
/// independently reinterpret Zarr v2 and v3 documents and then disagree about traversal.
#[derive(Debug)]
struct NgffNodeClassification {
    kind: NgffNodeKind,
    plate: Option<serde_json::Value>,
    ome_container: bool,
}

#[derive(Debug)]
enum NgffNodeKind {
    Image,
    Overlay { source: Option<PathBuf> },
    Array,
    Container,
}

struct NgffNodeClassifier;

impl NgffNodeClassifier {
    fn classify(directory: &Path) -> Result<NgffNodeClassification, Box<dyn std::error::Error>> {
        let facts = read_group_facts(directory)?;
        let plate = facts.as_ref().and_then(|facts| {
            facts
                .attributes
                .pointer("/ome/plate")
                .or_else(|| facts.attributes.get("plate"))
                .cloned()
        });
        let ome_container = facts
            .as_ref()
            .is_some_and(|facts| facts.attributes.get("ome").is_some());
        let kind = if facts.as_ref().is_some_and(facts_declare_multiscales) {
            NgffNodeKind::Image
        } else if facts.as_ref().is_some_and(facts_declare_overlay) {
            NgffNodeKind::Overlay {
                source: facts
                    .as_ref()
                    .and_then(|facts| facts_overlay_source(directory, facts)),
            }
        } else if directory.join(".zarray").is_file()
            || facts
                .as_ref()
                .is_some_and(|facts| facts.node_type.as_deref() == Some("array"))
        {
            NgffNodeKind::Array
        } else {
            NgffNodeKind::Container
        };
        Ok(NgffNodeClassification {
            kind,
            plate,
            ome_container,
        })
    }
}

fn read_group_facts(directory: &Path) -> Result<Option<GroupFacts>, Box<dyn std::error::Error>> {
    for (file, nested) in [("zarr.json", true), (".zattrs", false)] {
        let path = directory.join(file);
        if !path.is_file() {
            continue;
        }
        let document: serde_json::Value =
            serde_json::from_reader(BufReader::new(std::fs::File::open(path)?))?;
        let node_type = document
            .get("node_type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let attributes = if nested {
            document
                .get("attributes")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
        } else {
            document
        };
        return Ok(Some(GroupFacts {
            attributes,
            node_type,
        }));
    }
    Ok(None)
}

fn facts_declare_multiscales(facts: &GroupFacts) -> bool {
    facts
        .attributes
        .get("multiscales")
        .or_else(|| {
            facts
                .attributes
                .get("ome")
                .and_then(|ome| ome.get("multiscales"))
        })
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

fn facts_declare_overlay(facts: &GroupFacts) -> bool {
    facts
        .attributes
        .get("overlay")
        .and_then(|overlay| overlay.get("version"))
        .and_then(serde_json::Value::as_u64)
        == Some(1)
}

fn facts_overlay_source(directory: &Path, facts: &GroupFacts) -> Option<PathBuf> {
    let overlay = facts.attributes.get("overlay")?;
    if overlay.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return None;
    }
    let source = PathBuf::from(overlay.get("source")?.as_str()?);
    let source = if source.is_absolute() {
        source
    } else {
        directory.join(source)
    };
    source.canonicalize().ok()
}

fn plate_record_from_metadata(
    source: &CatalogSourceConfig,
    directory: &Path,
    plate: serde_json::Value,
) -> PlateRecord {
    let root = source.root.as_deref().unwrap_or(directory);
    let mut path = directory
        .strip_prefix(root)
        .unwrap_or(directory)
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Vec<_>>();
    if let Some(leaf) = path.last_mut() {
        *leaf = leaf
            .strip_suffix(".ome.zarr")
            .or_else(|| leaf.strip_suffix(".zarr"))
            .unwrap_or(leaf)
            .to_owned();
    }
    let names = |key: &str| {
        plate
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len)
    };
    let mut digest = Sha256::new();
    digest.update(directory.to_string_lossy().as_bytes());
    let digest = format!("{:x}", digest.finalize());
    PlateRecord {
        summary: PlateListEntry {
            id: digest[..16].to_owned(),
            source_id: source.id.clone(),
            name: plate
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| path.last().cloned().unwrap_or_else(|| "plate".into())),
            path,
            row_count: names("rows"),
            column_count: names("columns"),
            well_count: names("wells"),
            maximum_field_count: plate
                .get("field_count")
                .or_else(|| plate.get("fieldCount"))
                .and_then(serde_json::Value::as_u64),
            acquisition_count: names("acquisitions"),
        },
        directory: directory.to_owned(),
        metadata: plate,
        detail: None,
    }
}

fn walk_catalog_subtree(
    root: &Path,
    source: &CatalogSourceConfig,
) -> Result<UnifiedCatalogDiscovery, Box<dyn std::error::Error>> {
    let mut discovered = UnifiedCatalogDiscovery::default();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        if directory
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".rozt-analysis"))
        {
            let manifest = directory.join("collection.json");
            if manifest.is_file() {
                discovered.collection_manifests.push(manifest);
                continue;
            }
        }
        let classification = NgffNodeClassifier::classify(&directory)?;
        if let Some(plate) = classification.plate {
            discovered
                .plates
                .push(plate_record_from_metadata(source, &directory, plate));
        }
        match classification.kind {
            NgffNodeKind::Image => {
                discovered.datasets.push(directory);
                continue;
            }
            NgffNodeKind::Overlay {
                source: Some(image),
            } => {
                discovered.overlays.push(DiscoveredOverlay {
                    root: directory,
                    source: image,
                });
                continue;
            }
            NgffNodeKind::Overlay { source: None } | NgffNodeKind::Array => {
                continue;
            }
            NgffNodeKind::Container => {}
        }
        let mut children = std::fs::read_dir(&directory)?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                entry
                    .file_type()
                    .ok()
                    .filter(|kind| kind.is_dir() && !kind.is_symlink())
                    .and_then(|_| {
                        let name = entry.file_name();
                        let name = name.to_str()?;
                        let hidden = name.starts_with('.');
                        let reserved = matches!(name, "labels" | "tables" | "annotations");
                        let bulky =
                            matches!(name, "target" | "node_modules") || name.ends_with(".n5");
                        (!hidden && !bulky && (!classification.ome_container || !reserved))
                            .then(|| entry.path())
                    })
            })
            .collect::<Vec<_>>();
        children.sort_unstable();
        pending.extend(children.into_iter().rev());
    }
    discovered.sort();
    Ok(discovered)
}

/// Incremental scans cache each immediate source child as one independently signed subtree.
/// ROZT-published outputs update their exact subtree; a full audit bypasses every cached entry to
/// discover external deep changes whose ancestors retained timestamps.
fn discover_catalog_source(
    source: &CatalogSourceConfig,
    index: &CatalogIndex,
    full_audit: bool,
) -> Result<UnifiedCatalogDiscovery, Box<dyn std::error::Error>> {
    let Some(root) = source.root.as_ref() else {
        return Ok(UnifiedCatalogDiscovery::default());
    };
    let root_classification = NgffNodeClassifier::classify(root)?;
    if matches!(
        root_classification.kind,
        NgffNodeKind::Image | NgffNodeKind::Overlay { .. }
    ) {
        return walk_catalog_subtree(root, source);
    }
    let mut result = UnifiedCatalogDiscovery::default();
    // Preserve plate metadata declared directly on a configured source root, then scan its
    // children independently. A collection artifact is terminal.
    if let Some(plate) = root_classification.plate {
        result
            .plates
            .push(plate_record_from_metadata(source, root, plate));
    }
    if root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".rozt-analysis"))
        && root.join("collection.json").is_file()
    {
        result
            .collection_manifests
            .push(root.join("collection.json"));
        return Ok(result);
    }
    let mut children = std::fs::read_dir(root)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|kind| kind.is_dir() && !kind.is_symlink())
                .map(|_| entry.path())
        })
        .filter(|path| {
            !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('.'))
        })
        .collect::<Vec<_>>();
    children.sort_unstable();
    for child in children {
        let signature = catalog_index::PathSignature::read(&child)?;
        let cached = (!full_audit)
            .then(|| index.load_subtree(&source.id, &child, &signature))
            .transpose()?
            .flatten();
        let subtree = if let Some(cached) = cached {
            cached
        } else {
            let subtree = walk_catalog_subtree(&child, source)?;
            index.save_subtree(&source.id, &child, &signature, &subtree)?;
            subtree
        };
        result.append(subtree);
    }
    result.sort();
    Ok(result)
}

/// Find NGFF image groups rather than directories that merely happen to end in `.zarr`.
/// Once a multiscale group is found its array and label descendants cannot become independent
/// top-level datasets, so the traversal stops there.
fn discover_datasets(root: &Path) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut pending = vec![root.to_owned()];
    let mut datasets = Vec::new();
    while let Some(directory) = pending.pop() {
        let classification = NgffNodeClassifier::classify(&directory)?;
        match classification.kind {
            NgffNodeKind::Image => {
                datasets.push(directory);
                continue;
            }
            // An overlay's labels belong to the overlay dataset, not beside it.
            NgffNodeKind::Overlay { .. } | NgffNodeKind::Array => continue,
            NgffNodeKind::Container => {}
        }
        let mut children = std::fs::read_dir(&directory)?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                entry
                    .file_type()
                    .ok()
                    .filter(|kind| kind.is_dir() && !kind.is_symlink())
                    .and_then(|_| {
                        let hidden = entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| name.starts_with('.'));
                        let reserved = matches!(
                            entry.file_name().to_str(),
                            Some("labels" | "tables" | "annotations")
                        );
                        (!hidden && (!classification.ome_container || !reserved))
                            .then(|| entry.path())
                    })
            })
            .collect::<Vec<_>>();
        children.sort_unstable();
        pending.extend(children.into_iter().rev());
    }
    datasets.sort_unstable();
    Ok(datasets)
}

fn declares_multiscales(directory: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    Ok(matches!(
        NgffNodeClassifier::classify(directory)?.kind,
        NgffNodeKind::Image
    ))
}

fn discovered_dataset_name(scan_root: &Path, image_root: &Path) -> String {
    let logical = logical_dataset_path(image_root);
    let relative = logical.strip_prefix(scan_root).unwrap_or(logical);
    let source = if relative.as_os_str().is_empty() {
        logical
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("dataset")
    } else {
        relative.to_str().unwrap_or("dataset")
    };
    let source = source
        .strip_suffix(".ome.zarr")
        .or_else(|| source.strip_suffix(".zarr"))
        .unwrap_or(source);
    stable_dataset_name(source)
}

fn dataset_list_entries(
    datasets: &HashMap<String, PathBuf>,
    sources: &[CatalogSourceConfig],
) -> Vec<DatasetListEntry> {
    // OME-Zarr 0.6 scenes are logical images whose sources may deliberately use different
    // grids and timelines. Keep every child image in `datasets` so render routes and the image
    // group endpoint can address it, but publish the container only once in the catalog. The
    // first source referenced by the scene is the primary image used to open the scene; the UI
    // then loads the other scene sources as independently transformed channels.
    let scene_primaries = scene_catalog_primaries(datasets);
    let mut entries = datasets
        .iter()
        .filter_map(|(name, image_root)| {
            let scene = image_root
                .parent()
                .and_then(|parent| scene_primaries.get(parent).map(|primary| (parent, primary)));
            if scene.is_some_and(|(_, primary)| image_root != primary) {
                return None;
            }
            let logical = scene
                .map(|(container, _)| container)
                .unwrap_or_else(|| logical_dataset_path(image_root));
            let source = catalog_source_for_path(logical, sources);
            let root = source.and_then(|source| source.root.as_ref());
            let relative = root
                .and_then(|root| logical.strip_prefix(root).ok())
                .filter(|relative| !relative.as_os_str().is_empty());
            let mut path = relative
                .map(|relative| {
                    relative
                        .components()
                        .filter_map(|component| match component {
                            Component::Normal(value) => value.to_str().map(str::to_owned),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_else(|| vec![name.clone()]);
            if let Some(leaf) = path.last_mut() {
                *leaf = leaf
                    .strip_suffix(".ome.zarr")
                    .or_else(|| leaf.strip_suffix(".zarr"))
                    .unwrap_or(leaf)
                    .to_owned();
            }
            Some(DatasetListEntry {
                dataset_id: newvolim_protocol::DatasetId(name.clone()),
                name: name.clone(),
                source_id: source
                    .map(|source| source.id.clone())
                    .unwrap_or_else(|| "explicit".to_owned()),
                path,
                absolute_path: Some(logical.display().to_string()),
                overlay_of: None,
                overlays: Vec::new(),
                metadata: None,
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.path.cmp(&right.path).then(left.name.cmp(&right.name)));
    entries
}

/// Logical image container -> first registered source named by that container.
///
/// This is intentionally a catalog projection, not a rewrite of the dataset registry. Child
/// arrays retain stable route IDs and native storage; only their presentation in the picker is
/// collapsed to the scene that owns them.
fn scene_catalog_primaries(datasets: &HashMap<String, PathBuf>) -> HashMap<PathBuf, PathBuf> {
    let registered = datasets.values().cloned().collect::<HashSet<_>>();
    let parents = registered
        .iter()
        .filter_map(|path| path.parent().map(Path::to_owned))
        .collect::<HashSet<_>>();
    parents
        .into_iter()
        .filter_map(|container| {
            image_group::logical_container_members(&container)?
                .into_iter()
                .map(|(source, _derived)| source)
                .find(|source| registered.contains(source))
                .map(|primary| (container, primary))
        })
        .collect()
}

/// List overlay datasets at their own location, and cross-reference them with the image
/// datasets they overlay.
fn with_overlay_entries(
    mut entries: Vec<DatasetListEntry>,
    datasets: &HashMap<String, PathBuf>,
    overlays: &HashMap<String, PathBuf>,
    sources: &[CatalogSourceConfig],
) -> Vec<DatasetListEntry> {
    let plain_by_root: HashMap<&PathBuf, &String> = datasets
        .iter()
        .filter(|(name, _)| !overlays.contains_key(*name))
        .map(|(name, root)| (root, name))
        .collect();
    let overlay_paths = dataset_list_entries(overlays, sources);
    for entry in &mut entries {
        if let Some(overlay_entry) = overlay_paths.iter().find(|item| item.name == entry.name) {
            entry.path = overlay_entry.path.clone();
            entry.source_id = overlay_entry.source_id.clone();
            entry.overlay_of = datasets
                .get(&entry.name)
                .and_then(|root| plain_by_root.get(root))
                .map(|name| (*name).clone());
        }
    }
    let mut by_image: HashMap<String, Vec<String>> = HashMap::new();
    for entry in &entries {
        if let Some(image) = &entry.overlay_of {
            by_image
                .entry(image.clone())
                .or_default()
                .push(entry.name.clone());
        }
    }
    for entry in &mut entries {
        if let Some(mut names) = by_image.remove(&entry.name) {
            names.sort_unstable();
            entry.overlays = names;
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path).then(left.name.cmp(&right.name)));
    entries
}

fn hydrate_dataset_metadata(
    entries: &mut [DatasetListEntry],
    datasets: &HashMap<String, PathBuf>,
    index: &CatalogIndex,
    force: bool,
) -> (usize, usize) {
    // This compact record is the search index. It is rebuilt only during discovery and then
    // updated in memory after metadata writes; searches never walk the filesystem.
    let tasks = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.overlay_of.is_none())
        .filter(|(_, entry)| force || entry.metadata.is_none())
        .filter_map(|(index, entry)| datasets.get(&entry.name).cloned().map(|root| (index, root)))
        .collect::<Vec<_>>();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(tasks.len()));
    let workers = tasks.len().min(8).max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let tasks = &tasks;
            let next = &next;
            let results = &results;
            let catalog_index = index.clone();
            scope.spawn(move || loop {
                let task = next.fetch_add(1, Ordering::Relaxed);
                let Some((entry_index, root)) = tasks.get(task) else {
                    break;
                };
                let signature = catalog_index::metadata_signature(root);
                let cached = signature.as_ref().ok().and_then(|signature| {
                    (!force)
                        .then(|| catalog_index.load_metadata(root, signature).ok().flatten())
                        .flatten()
                });
                let reused = cached.is_some();
                let metadata = cached.unwrap_or_else(|| {
                    let metadata = catalog_metadata(root);
                    if let Ok(signature) = &signature {
                        if let Err(error) = catalog_index.save_metadata(root, signature, &metadata)
                        {
                            eprintln!("catalog metadata cache {}: {error}", root.display());
                        }
                    }
                    metadata
                });
                if let Ok(mut results) = results.lock() {
                    results.push((*entry_index, metadata, reused));
                }
            });
        }
    });
    let mut reused = 0;
    let mut loaded = 0;
    if let Ok(results) = results.into_inner() {
        for (index, metadata, was_reused) in results {
            entries[index].metadata = Some(metadata);
            if was_reused {
                reused += 1;
            } else {
                loaded += 1;
            }
        }
    }
    (reused, loaded)
}

fn logical_dataset_path(image_root: &Path) -> &Path {
    if image_root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
    {
        if let Some(parent) = image_root
            .parent()
            .filter(|parent| is_zarr_store_name(parent))
        {
            return parent;
        }
    }
    image_root
}

fn is_zarr_store_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".zarr"))
}

fn stable_dataset_name(source: &str) -> String {
    let mut name = String::with_capacity(source.len());
    for character in source.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            name.push(character);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-');
    let name = if name.is_empty() { "dataset" } else { name };
    if name.len() <= 64 {
        return name.to_owned();
    }
    let hash = source.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{}-{hash:08x}", &name[..47], hash = hash as u32)
}

fn is_dataset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn zarr_asset_path(root: &Path, asset: &str) -> Result<PathBuf, String> {
    let relative = Path::new(asset);
    if asset.is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("Zarr asset path must be a non-empty relative path".to_owned());
    }
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| "Zarr asset does not exist")?;
    if !path.starts_with(root) {
        return Err("Zarr asset escapes configured dataset root".to_owned());
    }
    Ok(path)
}

async fn render_frame(
    State(state): State<AppState>,
    Json(request): Json<FrameRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if request.view != RenderView::Volume {
        return Err((
            StatusCode::BAD_REQUEST,
            "HTTP /v1/frame returns one volume image; use WebSocket for orthogonal frames".into(),
        ));
    }
    // Stateless HTTP callers share the anonymous session. WebSocket connections receive a
    // unique server-assigned session below, which prevents cross-connection supersession.
    let rendered = enqueue_render(&state, SessionId(0), request).await?;
    let RenderOutput::Volume(rendered) = rendered else {
        unreachable!("volume HTTP request cannot produce slices")
    };
    let native_timing = rendered.native_timings.map_or_else(String::new, |timings| {
        format!(
            ", prepare;dur={:.3}, annotation_projection;dur={:.3}, source;dur={:.3};desc=\"{}\", graph;dur={:.3}, overlay_prepare;dur={:.3}, annotation_project_bin_gpu;dur={:.3}, annotation_raster_gpu;dur={:.3}, annotation_resolve_gpu;dur={:.3}, gpu_resolve_readback;dur={:.3}, attachments;dur={:.3}, overlays;dur={:.3}, encode;dur={:.3}",
            rendered.prepare_ms,
            rendered.annotation_projection_ms,
            timings.source_ms,
            if timings.source_cache_hit { "cache-hit" } else { "opened" },
            timings.frame_graph_ms,
            timings.overlay_prepare_ms,
            timings.annotation_project_bin_gpu_ms,
            timings.annotation_raster_gpu_ms,
            timings.annotation_resolve_gpu_ms,
            timings.resolve_readback_ms,
            rendered.attachment_ms,
            rendered.overlay_ms,
            rendered.encode_ms,
        )
    });
    let server_timing = HeaderValue::try_from(format!(
        "render;dur={:.3}, session;dur={:.3}, queue;dur={:.3}, gpu_worker;dur={:.3}, route;desc=\"{}\", objects;desc=\"{}/{}\"{}",
        rendered.render_ms,
        rendered.session_prepare_ms,
        rendered.queue_ms,
        rendered.portable_gpu_ms,
        rendered.renderer,
        rendered.objects_shown,
        rendered.objects_total,
        native_timing,
    ))
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encode render timing header".to_owned(),
        )
    })?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(rendered.mime_type),
            ),
            (
                header::HeaderName::from_static("server-timing"),
                server_timing,
            ),
        ],
        rendered.png,
    ))
}

/// Shares admission, extent, source authorization, and renderer controls across HTTP and
/// WebSocket transports. The dispatcher's response is final today; the protocol makes that
/// explicit so later preview/refining messages do not alter a client's frame contract.
async fn enqueue_render(
    state: &AppState,
    session_id: SessionId,
    request: FrameRequest,
) -> Result<RenderOutput, (StatusCode, String)> {
    let intent = request.render_intent;
    enqueue_render_work(
        state,
        session_id,
        request,
        VolumeRenderWork::Present(intent),
        None,
    )
    .await
}

async fn enqueue_render_work(
    state: &AppState,
    session_id: SessionId,
    request: FrameRequest,
    render_work: VolumeRenderWork,
    prepared_scene: Option<Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>>,
) -> Result<RenderOutput, (StatusCode, String)> {
    let session_started = Instant::now();
    validate_render_extent(request.width, request.height, request.view)
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    if request.slice_axis > 2 {
        return Err((
            StatusCode::BAD_REQUEST,
            "sliceAxis must be 0, 1, or 2".to_owned(),
        ));
    }
    let size = FrameSize::new(request.width, request.height)
        .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
    let controls = CameraControls {
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
        orientation: request.orientation,
        focus_xyz: request.focus_xyz,
    };
    let slice_zooms = request.slice_zooms.unwrap_or([f64::from(request.zoom); 3]);
    let controls = match request.view {
        RenderView::Volume => controls
            .validate()
            .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?,
        RenderView::Orthogonal => {
            if slice_zooms
                .iter()
                .any(|zoom| !zoom.is_finite() || *zoom < 0.25)
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "2D zoom must be finite and at least 0.25".to_owned(),
                ));
            }
            if controls.focus_xyz.is_some_and(|focus| {
                focus
                    .iter()
                    .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            }) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "2D focus must be normalized to finite values in 0..=1".to_owned(),
                ));
            }
            controls
        }
    };
    let crosshair =
        request_crosshair(&request).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let root = state.resolve_dataset(&request.dataset)?;
    let feature_root = state.resolve_features(&request.dataset)?;
    let captured_session = Some(
        state
            .sessions
            .session_for(&request.dataset, &root)
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
    );
    let session_prepare_ms = session_started.elapsed().as_secs_f64() * 1_000.0;
    let (response, response_receiver) = oneshot::channel();
    state
        .render_queue
        .try_send(RenderDispatchCommand::Render(FrameJob {
            admitted_at: Instant::now(),
            request_generation: request.request_id,
            session_prepare_ms,
            captured_session,
            prepared_scene,
            session_id,
            sessions: state.sessions.clone(),
            annotations: state.annotations.clone(),
            annotation_roots: state.catalog_snapshot()?.overlays.clone(),
            features: state.features.clone(),
            object_overlays: request.object_overlays,
            selected_label_overlays: request.selected_label_overlays,
            instance_overlays: request.instance_overlays,
            movie_scene: request.movie_scene,
            root,
            feature_root,
            size,
            controls,
            render_work,
            wants_depth: request.depth,
            lossy_interactive: request.lossy_interactive,
            view: request.view,
            crosshair,
            slice_zooms,
            response,
        }))
        .map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => (
                StatusCode::TOO_MANY_REQUESTS,
                "render admission queue is full; retry the newest view".to_owned(),
            ),
            mpsc::error::TrySendError::Closed(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer is shutting down".to_owned(),
            ),
        })?;
    let rendered = response_receiver
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "renderer stopped before completing the request".to_owned(),
            )
        })?
        .map_err(|error| {
            let status = if error == SUPERSEDED_MESSAGE {
                StatusCode::CONFLICT
            } else if error == PENDING_SESSION_LIMIT_MESSAGE {
                StatusCode::TOO_MANY_REQUESTS
            } else if is_unrenderable(&error) {
                StatusCode::UNPROCESSABLE_ENTITY
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, error)
        })?;

    Ok(rendered)
}

/// Crosshair coordinates are meaningful only for orthogonal views. Accepting a partial tuple
/// would silently substitute the centre slice for a user-selected location, so the wire format
/// is deliberately all-or-nothing.
fn request_crosshair(request: &FrameRequest) -> Result<Option<[u32; 3]>, String> {
    match (request.view, request.x, request.y, request.z) {
        (RenderView::Volume, None, None, None) => Ok(None),
        (RenderView::Volume, _, _, _) => {
            Err("volume frame requests must not include crosshair coordinates".to_owned())
        }
        (RenderView::Orthogonal, None, None, None) => Ok(None),
        (RenderView::Orthogonal, Some(x), Some(y), Some(z)) => Ok(Some([x, y, z])),
        (RenderView::Orthogonal, _, _, _) => Err(
            "orthogonal frame requests must provide all of x, y, and z or omit all three"
                .to_owned(),
        ),
    }
}

fn resolve_frame_dataset(
    datasets: &HashMap<String, PathBuf>,
    dataset: &str,
) -> Result<PathBuf, (StatusCode, String)> {
    if !is_dataset_name(dataset) {
        return Err((
            StatusCode::BAD_REQUEST,
            "frame dataset name is invalid".to_owned(),
        ));
    }
    datasets.get(dataset).cloned().ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            "unknown configured frame dataset".to_owned(),
        )
    })
}

async fn frame_socket(
    upgrade: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let session_id = SessionId(state.next_session_id.fetch_add(1, Ordering::Relaxed));
    let scope = current_view_scope();
    upgrade.on_upgrade(move |socket| {
        REQUEST_VIEW_SCOPE.scope(scope, serve_frame_socket(socket, state, session_id))
    })
}

struct SocketRenderCompletion {
    generation: u64,
    request: FrameRequest,
    preview_sent: bool,
    refinement_passes: u16,
    refinement: RefinementTelemetry,
    work: VolumeRenderWork,
    prepared_scene: Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>,
    result: Result<RenderOutput, (StatusCode, String)>,
}

#[derive(Clone, Copy, Debug, Default)]
struct RefinementTelemetry {
    passes: u16,
    render_ms: f64,
    gpu_ms: f64,
    queue_ms: f64,
    /// Work since the last image sent to the browser. Long convergence publishes a checkpoint
    /// when this reaches the bounded interval; short convergence still emits only preview/final.
    since_present_ms: f64,
}

fn spawn_socket_render(
    state: AppState,
    session_id: SessionId,
    generation: u64,
    request: FrameRequest,
    preview_sent: bool,
    refinement_passes: u16,
    refinement: RefinementTelemetry,
    work: VolumeRenderWork,
    prepared_scene: Arc<std::sync::OnceLock<Result<PreparedScientificScene, String>>>,
    delay: Option<Duration>,
    completed: mpsc::UnboundedSender<SocketRenderCompletion>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let result = enqueue_render_work(
            &state,
            session_id,
            request.clone(),
            work,
            Some(prepared_scene.clone()),
        )
        .await;
        let _ = completed.send(SocketRenderCompletion {
            generation,
            request,
            preview_sent,
            refinement_passes,
            refinement,
            work,
            prepared_scene,
            result,
        });
    })
}

async fn send_socket_volume(
    socket: &mut WebSocket,
    request: &FrameRequest,
    mut rendered: RenderedFrame,
    progress: &'static str,
    refinement: RefinementTelemetry,
) -> Result<(), axum::Error> {
    if !request.depth {
        rendered.ray_distance_pfm = None;
    }
    let codec = rendered.codec;
    let progress = match progress {
        "preview" => FrameProgress::Preview,
        "refining" => FrameProgress::Refining,
        "final" => FrameProgress::Final,
        other => {
            return Err(axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unsupported volume frame progress {other}"),
            )))
        }
    };
    let renderer = if rendered.renderer.starts_with("palace-vulkan") {
        FrameRenderer::PalaceVulkan
    } else if rendered.renderer.starts_with("portable") {
        FrameRenderer::Portable
    } else {
        FrameRenderer::VulkanFallback
    };
    let frame = BinaryVolumeFrame {
        request_id: request.request_id,
        view_generation: request.view_generation,
        scene_revision: request.scene_revision,
        width: request.width,
        height: request.height,
        codec,
        progress,
        renderer,
        timings: FrameTimings {
            render_ms: rendered.render_ms as f32,
            session_ms: rendered.session_prepare_ms as f32,
            scene_prepare_ms: rendered.prepare_ms as f32,
            annotation_projection_ms: rendered.annotation_projection_ms as f32,
            queue_ms: rendered.queue_ms as f32,
            gpu_ms: rendered.portable_gpu_ms as f32,
            resolve_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.resolve_readback_ms) as f32,
            source_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.source_ms) as f32,
            frame_graph_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.frame_graph_ms) as f32,
            overlay_prepare_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.overlay_prepare_ms)
                as f32,
            annotation_project_bin_gpu_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.annotation_project_bin_gpu_ms)
                as f32,
            annotation_raster_gpu_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.annotation_raster_gpu_ms)
                as f32,
            annotation_resolve_gpu_ms: rendered
                .native_timings
                .map_or(0.0, |timings| timings.annotation_resolve_gpu_ms)
                as f32,
            route_ms: rendered.attachment_ms as f32,
            overlay_ms: rendered.overlay_ms as f32,
            encode_ms: rendered.encode_ms as f32,
            refinement_ms: refinement.render_ms as f32,
            refinement_gpu_ms: refinement.gpu_ms as f32,
            refinement_queue_ms: refinement.queue_ms as f32,
            package_ms: 0.0,
            portable_pack_ms: rendered.portable_phases.pack_ms as f32,
            portable_prepare_ms: rendered.portable_phases.prepare_ms as f32,
            portable_submit_wait_ms: rendered.portable_phases.submit_wait_ms as f32,
            portable_decode_ms: rendered.portable_phases.decode_ms as f32,
        },
        cache: FrameCacheTelemetry {
            chunk_hits: rendered.cache.chunk_hits,
            chunk_misses: rendered.cache.chunk_misses,
            page_hits: rendered.cache.page_hits,
            page_misses: rendered.cache.page_misses,
        },
        portable_passes: u32::try_from(rendered.portable_phases.passes).unwrap_or(u32::MAX),
        refinement_passes: refinement.passes,
        objects_shown: (rendered.objects_total > 0).then_some(rendered.objects_shown),
        objects_total: (rendered.objects_total > 0).then_some(rendered.objects_total),
        color: rendered.png,
        depth: rendered.ray_distance_pfm,
    };
    let bytes = frame.encode().map_err(|message| {
        axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message,
        ))
    })?;
    socket.send(Message::Binary(bytes.into())).await
}

/// Receive camera changes while Palace is refining. One settled request may produce a first
/// `refining` image and one `final` image; intermediate passes stay on the GPU. A newer request
/// aborts this socket's waiter immediately, enters the global newest-per-session queue, and the
/// bounded active Palace pass remains the only unavoidable cancellation latency.
async fn serve_frame_socket(mut socket: WebSocket, state: AppState, session_id: SessionId) {
    const MAX_REFINEMENT_PASSES: u16 = 128;
    const REFINEMENT_CHECKPOINT_MS: f64 = 600.0;
    let (completed_tx, mut completed_rx) = mpsc::unbounded_channel();
    let mut generation = 0_u64;
    let mut last_presented_generation = 0_u64;
    let mut active: Option<tokio::task::JoinHandle<()>> = None;
    // Scene revisions are immutable for this socket. Camera messages refer to them by number and
    // therefore never repeat dataset/layer/overlay state on pointer motion.
    let mut volume_scenes = HashMap::<u64, InstalledVolumeScene>::new();

    loop {
        tokio::select! {
        message = socket.recv() => {
        let Some(message) = message else { break };
        let message = match message {
            Ok(Message::Text(text)) => {
                if text.len() > MAX_SOCKET_REQUEST_BYTES {
                    if send_socket_error(
                        &mut socket,
                        None,
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "frame request is too large",
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                    continue;
                }
                text
            }
            Ok(Message::Binary(bytes)) => {
                let kind = bytes.get(6).copied();
                if kind == Some(2) {
                    match newvolim_protocol::BinarySetVolumeScene::decode(&bytes) {
                        Ok(message) => {
                            if let Some(existing) = volume_scenes.get(&message.scene_revision) {
                                if existing.scene != message.scene {
                                    if send_socket_error(
                                        &mut socket,
                                        None,
                                        StatusCode::CONFLICT,
                                        "volume scene revision was reused with different state",
                                    ).await.is_err() { break; }
                                }
                            } else {
                                volume_scenes.insert(message.scene_revision, InstalledVolumeScene {
                                    scene: message.scene,
                                    prepared: Arc::new(std::sync::OnceLock::new()),
                                });
                            }
                            continue;
                        }
                        Err(error) => {
                            eprintln!("binary SetVolumeScene rejected: {error}");
                            if send_socket_error(&mut socket, None, StatusCode::BAD_REQUEST, &error)
                                .await.is_err() { break; }
                            continue;
                        }
                    }
                }
                if kind == Some(3) {
                    let camera = match newvolim_protocol::BinaryRenderVolume::decode(&bytes) {
                        Ok(camera) => camera,
                        Err(error) => {
                            if send_socket_error(&mut socket, None, StatusCode::BAD_REQUEST, &error)
                                .await.is_err() { break; }
                            continue;
                        }
                    };
                    let Some(installed) = volume_scenes.get(&camera.scene_revision).cloned() else {
                        eprintln!(
                            "binary RenderVolume references unknown scene revision {}; installed revisions: {:?}",
                            camera.scene_revision,
                            volume_scenes.keys().collect::<Vec<_>>()
                        );
                        if send_socket_error(
                            &mut socket,
                            Some(camera.request_id),
                            StatusCode::CONFLICT,
                            "unknown volume scene revision",
                        ).await.is_err() { break; }
                        continue;
                    };
                    let request = FrameRequest {
                        dataset: installed.scene.dataset,
                        width: camera.width,
                        height: camera.height,
                        orbit_x: 0,
                        orbit_y: 0,
                        zoom: camera.zoom,
                        focus_xyz: camera.focus_xyz,
                        orientation: Some(camera.orientation),
                        request_id: camera.request_id,
                        view_generation: camera.view_generation,
                        scene_revision: camera.scene_revision,
                        view: RenderView::Volume,
                        render_intent: camera.render_intent,
                        depth: camera.depth,
                        lossy_interactive: camera.lossy_interactive,
                        x: None,
                        y: None,
                        z: None,
                        slice_axis: default_slice_axis(),
                        slice_zooms: None,
                        object_overlays: installed.scene.object_overlays,
                        selected_label_overlays: installed.scene.selected_label_overlays,
                        movie_scene: installed.scene.movie_scene,
                        instance_overlays: installed.scene.instance_overlays,
                    };
                    generation = generation.wrapping_add(1);
                    let work = if request.render_intent == VolumeRenderIntent::Final {
                        VolumeRenderWork::Refine
                    } else {
                        VolumeRenderWork::Present(request.render_intent)
                    };
                    active = Some(spawn_socket_render(
                        state.clone(), session_id, generation, request, false, 0,
                        RefinementTelemetry::default(), work, installed.prepared, None,
                        completed_tx.clone(),
                    ));
                    continue;
                }
                if send_socket_error(
                    &mut socket,
                    None,
                    StatusCode::BAD_REQUEST,
                    "unknown binary frame message",
                ).await.is_err() { break; }
                continue;
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {
                if send_socket_error(
                    &mut socket,
                    None,
                    StatusCode::BAD_REQUEST,
                    "frame request must be JSON text",
                )
                .await
                .is_err()
                {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };
        match serde_json::from_str::<SocketRequest>(&message) {
            Ok(SocketRequest::Channel(edit)) => {
                let request_id = edit.request_id;
                let dataset = edit.dataset.clone();
                let reply = match apply_channel_edit(&state, edit.dataset, edit.edit).await {
                    Ok(layers) => serde_json::to_string(&FrameSocketControlReply::Channels {
                        request_id,
                        dataset,
                        layers,
                    })
                    .expect("FrameSocketControlReply is serializable"),
                    Err((status, message)) => {
                        if send_socket_error(&mut socket, Some(request_id), status, &message)
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                if socket.send(Message::Text(reply.into())).await.is_err() {
                    break;
                }
                continue;
            }
            Ok(SocketRequest::Visibility(edit)) => {
                let request_id = edit.request_id;
                let dataset = edit.dataset.clone();
                let reply =
                    match apply_layer_visibility(&state, edit.dataset, edit.layer_id, edit.visible)
                        .await
                    {
                        Ok(layers) => serde_json::to_string(&FrameSocketControlReply::Channels {
                            request_id,
                            dataset,
                            layers,
                        })
                        .expect("FrameSocketControlReply is serializable"),
                        Err((status, message)) => {
                            if send_socket_error(&mut socket, Some(request_id), status, &message)
                                .await
                                .is_err()
                            {
                                break;
                            }
                            continue;
                        }
                    };
                if socket.send(Message::Text(reply.into())).await.is_err() {
                    break;
                }
                continue;
            }
            Ok(SocketRequest::Frame(request)) => {
                if send_socket_error(
                    &mut socket,
                    Some(request.request_id),
                    StatusCode::BAD_REQUEST,
                    "JSON frame requests were removed; use SetVolumeScene and RenderVolume binary messages",
                )
                .await
                .is_err()
                {
                    break;
                }
                continue;
            }
            Err(error) => {
                if send_socket_error(
                    &mut socket,
                    None,
                    StatusCode::BAD_REQUEST,
                    &format!("invalid frame request: {error}"),
                )
                .await
                .is_err()
                {
                    break;
                }
                continue;
            }
        }
        }
        Some(completion) = completed_rx.recv() => {
            if completion.generation != generation {
                // A moving camera can submit faster than one Palace pass. The global queue still
                // keeps only the newest pending pose, but an already-running interactive pass is
                // useful: publish it as the next monotonic animation frame instead of throwing it
                // away and starving presentation until pointer input slows down.
                if completion.generation > last_presented_generation
                    && matches!(completion.work, VolumeRenderWork::Present(VolumeRenderIntent::Interactive))
                {
                    if let Ok(RenderOutput::Volume(rendered)) = completion.result {
                        if send_socket_volume(
                            &mut socket,
                            &completion.request,
                            rendered,
                            "preview",
                            completion.refinement,
                        ).await.is_err() {
                            break;
                        }
                        last_presented_generation = completion.generation;
                    }
                }
                continue;
            }
            active = None;
            let request_id = completion.request.request_id;
            match completion.result {
                Ok(RenderOutput::Volume(rendered)) => {
                    let final_frame = rendered.progress == "final";
                    let interactive = matches!(
                        completion.work,
                        VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                    );
                    if final_frame || interactive {
                        let progress = if final_frame { "final" } else { "preview" };
                        if send_socket_volume(
                            &mut socket,
                            &completion.request,
                            rendered,
                            progress,
                            completion.refinement,
                        )
                            .await
                            .is_err()
                        {
                            break;
                        }
                        last_presented_generation = completion.generation;
                    } else {
                        let checkpoint = completion.preview_sent
                            && matches!(
                                completion.work,
                                VolumeRenderWork::Present(VolumeRenderIntent::Settled)
                            );
                        if (!completion.preview_sent || checkpoint)
                            && send_socket_volume(
                                &mut socket,
                                &completion.request,
                                rendered,
                                "refining",
                                completion.refinement,
                            )
                            .await
                            .is_err()
                        {
                            break;
                        }
                        active = Some(spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            completion.refinement_passes,
                            completion.refinement,
                            VolumeRenderWork::Refine,
                            completion.prepared_scene,
                            Some(PALACE_REFINEMENT_IDLE),
                            completed_tx.clone(),
                        ));
                    }
                }
                Ok(RenderOutput::Refinement(refined)) => {
                    let mut refinement = completion.refinement;
                    refinement.passes = refinement.passes.saturating_add(1);
                    refinement.render_ms += refined.render_ms;
                    refinement.gpu_ms += refined.native_timings.resolve_readback_ms;
                    refinement.queue_ms += refined.queue_ms;
                    refinement.since_present_ms += refined.render_ms;
                    let _renderer = refined.renderer;
                    if completion.refinement_passes >= MAX_REFINEMENT_PASSES {
                        if send_socket_error(
                            &mut socket,
                            Some(request_id),
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "Palace did not converge within the bounded refinement pass limit",
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    } else {
                        let work = if refined.progress == "final"
                            || refinement.since_present_ms >= REFINEMENT_CHECKPOINT_MS
                        {
                            refinement.since_present_ms = 0.0;
                            VolumeRenderWork::Present(VolumeRenderIntent::Settled)
                        } else {
                            VolumeRenderWork::Refine
                        };
                        active = Some(spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            completion.refinement_passes.saturating_add(1),
                            refinement,
                            work,
                            completion.prepared_scene,
                            None,
                            completed_tx.clone(),
                        ));
                    }
                }
                Ok(RenderOutput::Orthogonal(_)) => unreachable!("orthogonal socket requests are rejected"),
                Err((status, message)) => {
                    if completion.work == VolumeRenderWork::Refine
                        && completion.refinement_passes == 0
                        && completion.request.render_intent == VolumeRenderIntent::Final
                    {
                        active = Some(spawn_socket_render(
                            state.clone(),
                            session_id,
                            generation,
                            completion.request,
                            true,
                            0,
                            completion.refinement,
                            VolumeRenderWork::Present(VolumeRenderIntent::Settled),
                            completion.prepared_scene,
                            None,
                            completed_tx.clone(),
                        ));
                        continue;
                    }
                    if send_socket_error(&mut socket, Some(request_id), status, &message)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        else => break,
        }
    }
    if let Some(active) = active {
        active.abort();
    }
    // Session ids are never reused. Explicitly retire this socket's ordering state and pending
    // frame instead of relying on an LRU heuristic in the long-lived renderer task.
    let _ = state
        .render_queue
        .send(RenderDispatchCommand::Close(session_id))
        .await;
}

async fn send_socket_error(
    socket: &mut WebSocket,
    request_id: Option<u64>,
    status: StatusCode,
    message: &str,
) -> Result<(), axum::Error> {
    let error = FrameSocketControlReply::Error {
        request_id,
        status: status.as_u16(),
        message: message.to_owned(),
        code: if is_unrenderable(message) {
            Some("unrenderable".to_owned())
        } else if message == SUPERSEDED_MESSAGE {
            Some("superseded".to_owned())
        } else {
            None
        },
    };
    socket
        .send(Message::Text(
            serde_json::to_string(&error)
                .expect("FrameSocketControlReply is serializable")
                .into(),
        ))
        .await
}

const SUPERSEDED_MESSAGE: &str = "superseded by a newer frame request";
const SESSION_CLOSED_MESSAGE: &str = "frame session closed";

#[derive(Clone, Debug)]
struct PalaceNativeConfig {
    cpu_cache_bytes: usize,
    gpu_cache_bytes: u64,
    cached_datasets: usize,
    devices: Vec<usize>,
}

impl Default for PalaceNativeConfig {
    fn default() -> Self {
        Self {
            cpu_cache_bytes: 512 * 1024 * 1024,
            gpu_cache_bytes: 512 * 1024 * 1024,
            cached_datasets: 32,
            devices: vec![0],
        }
    }
}

enum PalaceNativeRequest {
    Render {
        root: PathBuf,
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        annotations: Vec<palace_frame::ProjectedAnnotationPrimitive>,
        world_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
        masks: Vec<NativeMaskVolume>,
        markers: Vec<NativeProjectedMarker>,
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
        response: std::sync::mpsc::SyncSender<Result<PersistentRenderResult, String>>,
    },
    Refine {
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        frame_duration: Duration,
        response: std::sync::mpsc::SyncSender<Result<PersistentRefineResult, String>>,
    },
    Shutdown,
}

/// Sendable handle for a Palace renderer which remains on one dedicated OS thread.
///
/// `palace_core::RunTime` and its operator graphs deliberately contain thread-affine state and
/// are not `Send`. Creating them inside this worker, rather than moving them into a Tokio blocking
/// task, lets Palace retain Vulkan pipelines, feedback state, and CPU/GPU allocations across all
/// server frames.
#[derive(Clone)]
struct PalaceNativeService {
    worker: Arc<PalaceNativeWorker>,
}

struct PalaceNativeWorker {
    requests: std::sync::mpsc::Sender<PalaceNativeRequest>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for PalaceNativeWorker {
    fn drop(&mut self) {
        // No service handles remain, so no producer can race this sentinel. Joining keeps the
        // Vulkan runtime alive until all of its driver-owned state has been destroyed instead of
        // letting process/test teardown race a detached render thread.
        let _ = self.requests.send(PalaceNativeRequest::Shutdown);
        if let Ok(thread) = self.thread.get_mut() {
            if let Some(thread) = thread.take() {
                let _ = thread.join();
            }
        }
    }
}

impl PalaceNativeService {
    fn start(config: PalaceNativeConfig) -> Result<Self, String> {
        let (requests, receiver) = std::sync::mpsc::channel::<PalaceNativeRequest>();
        let thread = std::thread::Builder::new()
            .name("rozt-palace-vulkan".into())
            .spawn(move || {
                let make_renderer = || -> Result<PersistentFrameRenderer, String> {
                    let mut renderer = PersistentFrameRenderer::with_runtime_config(
                        config.cpu_cache_bytes,
                        config.gpu_cache_bytes,
                        config.cached_datasets,
                        config.devices.clone(),
                    )
                    .map_err(|error| error.to_string())?;
                    renderer
                        .prewarm_native_scalar_pipelines()
                        .map_err(|error| format!("Palace native pipeline prewarm failed: {error}"))?;
                    Ok(renderer)
                };
                let mut renderer = make_renderer();
                while let Ok(request) = receiver.recv() {
                    match request {
                        PalaceNativeRequest::Render {
                            root,
                            size,
                            controls,
                            transfers,
                            annotations,
                            world_annotations,
                            masks,
                            markers,
                            mask_camera,
                            policy,
                            response,
                        } => {
                            let result = match renderer.as_mut() {
                                Ok(renderer) => match transfers.as_slice() {
                                    [(source, transfer)] if !annotations.is_empty() || world_annotations.is_some() || !masks.is_empty() || !markers.is_empty() => renderer
                                        .render_local_zarr_scalar_selection_with_annotations_versioned_using(
                                            &source.root, source.selection.clone(), size, controls, *transfer, &annotations,
                                            world_annotations.as_ref(), &masks, &markers, mask_camera, policy,
                                        ),
                                    [(source, transfer)] => renderer
                                        .render_local_zarr_scalar_selection_versioned_using(
                                            &source.root, source.selection.clone(), size, controls, *transfer, policy,
                                        ),
                                    channels @ [_, _, ..] if channels.len() <= 4 => renderer
                                        .render_local_zarr_multi_scalar_selections_versioned_using(
                                            channels.iter().map(|(source, _)| source.clone()).collect(),
                                            size,
                                            controls,
                                            channels.iter().map(|(_, transfer)| *transfer).collect(),
                                            &annotations,
                                            world_annotations.as_ref(),
                                            &masks,
                                            &markers,
                                            mask_camera,
                                            policy,
                                        ),
                                    [] => renderer
                                        .render_local_zarr_with_camera_attachments_using_versioned(
                                            &root,
                                            size,
                                            controls,
                                            palace_frame::CameraRenderOptions::default(),
                                        ),
                                    _ => Err(palace_frame::FrameError::InvalidTransfer),
                                }
                                .map_err(|error| error.to_string()),
                                Err(error) => Err(error.clone()),
                            };
                            if result.is_err() {
                                renderer = make_renderer();
                            }
                            let _ = response.send(result);
                        }
                        PalaceNativeRequest::Refine {
                            size,
                            controls,
                            transfers,
                            frame_duration,
                            response,
                        } => {
                            let result = match renderer.as_mut() {
                                Ok(renderer) => match transfers.as_slice() {
                                    [(source, transfer)] => renderer
                                        .refine_local_zarr_scalar_selection_versioned(
                                            &source.root, source.selection.clone(), size, controls, *transfer,
                                            frame_duration,
                                        ),
                                    channels @ [_, _, ..] if channels.len() <= 4 => renderer
                                        .refine_local_zarr_multi_scalar_selections_versioned(
                                            channels.iter().map(|(source, _)| source.clone()).collect(),
                                            size,
                                            controls,
                                            channels.iter().map(|(_, transfer)| *transfer).collect(),
                                            frame_duration,
                                        ),
                                    _ => Err(palace_frame::FrameError::InvalidTransfer),
                                }
                                .map_err(|error| error.to_string()),
                                Err(error) => Err(error.clone()),
                            };
                            if result.is_err() {
                                renderer = make_renderer();
                            }
                            let _ = response.send(result);
                        }
                        PalaceNativeRequest::Shutdown => break,
                    }
                }
            })
            .map_err(|error| format!("could not start Palace Vulkan worker: {error}"))?;
        Ok(Self {
            worker: Arc::new(PalaceNativeWorker {
                requests,
                thread: std::sync::Mutex::new(Some(thread)),
            }),
        })
    }

    fn render(
        &self,
        root: &Path,
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        annotations: Vec<palace_frame::ProjectedAnnotationPrimitive>,
        world_annotations: Option<palace_frame::NativeWorldAnnotationPacket>,
        masks: Vec<NativeMaskVolume>,
        markers: Vec<NativeProjectedMarker>,
        mask_camera: Option<palace_frame::CameraRayBasis>,
        policy: ProgressiveFramePolicy,
    ) -> Result<PersistentRenderResult, String> {
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        self.worker
            .requests
            .send(PalaceNativeRequest::Render {
                root: root.to_path_buf(),
                size,
                controls,
                transfers,
                annotations,
                world_annotations,
                masks,
                markers,
                mask_camera,
                policy,
                response,
            })
            .map_err(|_| "Palace Vulkan worker stopped".to_owned())?;
        receive
            .recv()
            .map_err(|_| "Palace Vulkan worker dropped a frame".to_owned())?
    }

    fn refine(
        &self,
        size: FrameSize,
        controls: CameraControls,
        transfers: Vec<(ScalarVolumeSource, ScalarTransfer)>,
        frame_duration: Duration,
    ) -> Result<PersistentRefineResult, String> {
        let (response, receive) = std::sync::mpsc::sync_channel(1);
        self.worker
            .requests
            .send(PalaceNativeRequest::Refine {
                size,
                controls,
                transfers,
                frame_duration,
                response,
            })
            .map_err(|_| "Palace Vulkan worker stopped".to_owned())?;
        receive
            .recv()
            .map_err(|_| "Palace Vulkan worker dropped a refinement".to_owned())?
    }
}

/// Owns the Palace admission boundary. Exactly one job may be in its serialized GPU stage, while
/// one preceding job may finish CPU overlays/encoding concurrently. Pending work remains
/// latest-only per session and interactive presentation outranks background refinement.
async fn render_dispatcher(
    mut jobs: mpsc::Receiver<RenderDispatchCommand>,
    palace_config: PalaceNativeConfig,
) {
    let (completed_tx, mut completed_rx) = mpsc::unbounded_channel::<RenderCompletion>();
    let (stage_tx, mut stage_rx) = mpsc::unbounded_channel::<u64>();
    let palace_native = match PalaceNativeService::start(palace_config) {
        Ok(service) => Some(service),
        Err(error) => {
            eprintln!("Palace Vulkan worker unavailable: {error}");
            None
        }
    };
    let mut pending = PendingJobs::default();
    let mut gpu_owner = None::<u64>;
    let mut running = HashSet::<u64>::new();
    let mut latest_request = HashMap::<SessionId, u64>::new();
    let mut next_dispatch_id = 1_u64;
    let mut input_open = true;

    loop {
        if gpu_owner.is_none() && running.len() < 2 {
            if let Some(job) = pending.take_next() {
                let dispatch_id = next_dispatch_id;
                next_dispatch_id = next_dispatch_id.wrapping_add(1).max(1);
                running.insert(dispatch_id);
                gpu_owner = Some(dispatch_id);
                start_render(
                    dispatch_id,
                    job,
                    &completed_tx,
                    &stage_tx,
                    palace_native.clone(),
                );
                continue;
            }
        }
        if !input_open && running.is_empty() {
            break;
        }
        tokio::select! {
            command = jobs.recv(), if input_open => match command {
                Some(RenderDispatchCommand::Render(job)) => {
                    let latest = latest_request.entry(job.session_id).or_insert(job.request_generation);
                    if job.request_generation < *latest {
                        let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
                        continue;
                    }
                    *latest = (*latest).max(job.request_generation);
                    if gpu_owner.is_none() && running.len() < 2 {
                    let dispatch_id = next_dispatch_id;
                    next_dispatch_id = next_dispatch_id.wrapping_add(1).max(1);
                    running.insert(dispatch_id);
                    gpu_owner = Some(dispatch_id);
                    start_render(
                        dispatch_id,
                        job,
                        &completed_tx,
                        &stage_tx,
                        palace_native.clone(),
                    );
                    } else {
                        admit_pending(&mut pending, job);
                    }
                }
                Some(RenderDispatchCommand::Close(session_id)) => {
                    close_render_session(&mut latest_request, &mut pending, session_id);
                }
                None => input_open = false,
            },
            Some(dispatch_id) = stage_rx.recv() => {
                if gpu_owner == Some(dispatch_id) {
                    gpu_owner = None;
                }
            }
            Some(completion) = completed_rx.recv() => {
                running.remove(&completion.dispatch_id);
                if gpu_owner == Some(completion.dispatch_id) {
                    gpu_owner = None;
                }
                let _ = completion.response.send(completion.result);
            }
            else => break,
        }
    }
}

fn close_render_session(
    latest_request: &mut HashMap<SessionId, u64>,
    pending: &mut PendingJobs,
    session_id: SessionId,
) {
    latest_request.remove(&session_id);
    pending.close(session_id);
}

/// The 3D detection markers for a frame: every requested overlay over the session's level-zero
/// spacing, decimated to the default budget.
fn session_object_markers(
    session: &LocalSession,
    features: &FeatureStore,
    root: &Path,
    overlays: &[ObjectOverlayRequest],
    selected_labels: &[SelectedLabel3dRequest],
) -> Result<Arc<MarkerSet>, String> {
    if overlays.is_empty() && selected_labels.is_empty() {
        return Ok(Arc::new(MarkerSet::default()));
    }
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("object markers need level-zero spacing")?;
    features.scene_markers(
        root,
        overlays,
        selected_labels,
        spacing.map(f64::from),
        newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
    )
}

fn refine_volume_frame(
    session: Option<&LocalSession>,
    size: FrameSize,
    controls: CameraControls,
    palace_native: Option<&PalaceNativeService>,
) -> Result<PersistentRefineResult, String> {
    let session = session.ok_or("Palace refinement has no captured image recipe")?;
    let (_native_root, transfers) = palace_native_scalar_request(session)
        .ok_or("Palace refinement scene no longer satisfies native capability")?;
    palace_native
        .ok_or("Palace Vulkan worker is unavailable")?
        .refine(size, controls, transfers, PALACE_REFINEMENT_BUDGET)
}

/// Materialize every camera-independent part of an immutable socket scene exactly once.
/// `BinarySetVolumeScene` owns the revision boundary; channel or overlay edits install a new
/// revision, while camera messages only clone these shared session/marker handles.
struct PreparedSceneBuilder<'a> {
    sessions: &'a SessionStore,
    annotations: &'a AnnotationStore,
    annotation_roots: &'a HashMap<String, PathBuf>,
    features: &'a FeatureStore,
}

impl PreparedSceneBuilder<'_> {
    fn prepare(
        &self,
        mut session: Option<LocalSession>,
        feature_root: &Path,
        scene: Option<&newvolim_protocol::SceneSnapshot>,
        object_overlays: &[ObjectOverlayRequest],
        selected_label_overlays: &[SelectedLabel3dRequest],
        instance_overlays: &[newvolim_protocol::ImageInstanceOverlays],
    ) -> Result<PreparedScientificScene, String> {
        let markers = if let Some(session) = session.as_mut() {
            scene.map_or(Ok(()), |scene| movie_job::apply_scene(session, scene))?;
            bind_instance_annotations(
                session,
                self.sessions,
                self.annotations,
                self.annotation_roots,
                scene.map(|scene| scene.layers.as_slice()),
            )?;
            let overlays = scene
                .map(|scene| scene.object_overlays.as_slice())
                .unwrap_or(object_overlays);
            let primary = session_object_markers(
                session,
                self.features,
                feature_root,
                overlays,
                selected_label_overlays,
            )?;
            let mut markers = (*primary).clone();
            let peers = placed_instance_overlays(
                session,
                self.features,
                self.annotation_roots,
                instance_overlays,
            )?;
            markers.layers.extend(peers.layers);
            markers.points.extend(peers.points);
            markers.segments.extend(peers.segments);
            markers.masks.extend(peers.masks);
            Arc::new(markers)
        } else {
            Arc::new(MarkerSet::default())
        };
        Ok(PreparedScientificScene { session, markers })
    }
}

/// Frozen jobs already carry the exact annotation layers captured at submission. They still use
/// the same prepared-scene boundary as interactive and thumbnail rendering; only the annotation
/// provider differs from the live store.
pub(crate) fn prepare_frozen_scientific_scene(
    mut session: LocalSession,
    scene: &newvolim_protocol::SceneSnapshot,
    annotations: &[annotation_store::AnnotationLayer],
    features: &FeatureStore,
    feature_root: &Path,
) -> Result<PreparedScientificScene, String> {
    movie_job::apply_scene(&mut session, scene)?;
    let visible = annotations
        .iter()
        .filter(|layer| {
            scene
                .layers
                .iter()
                .find(|state| {
                    state.stable_key == format!("annotation:{}", layer.id)
                        || state.stable_key == format!("annotation:primary:{}", layer.id)
                })
                .map_or(layer.visible, |state| state.visible)
        })
        .flat_map(|layer| layer.annotations.iter().cloned())
        .collect::<Vec<_>>();
    session
        .set_qupath_annotations(&visible)
        .map_err(|error| error.to_string())?;
    let spacing = session
        .portable_level_spacings()
        .map_err(|error| error.to_string())?
        .into_iter()
        .next()
        .ok_or("prepared export needs level-zero spacing")?
        .map(f64::from);
    let markers = features.object_markers(
        feature_root,
        &scene.object_overlays,
        spacing,
        newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
    )?;
    Ok(PreparedScientificScene {
        session: Some(session),
        markers,
    })
}

fn prepare_volume_scene(job: &FrameJob) -> Result<PreparedScientificScene, String> {
    PreparedSceneBuilder {
        sessions: &job.sessions,
        annotations: &job.annotations,
        annotation_roots: &job.annotation_roots,
        features: &job.features,
    }
    .prepare(
        job.captured_session.clone(),
        &job.feature_root,
        job.movie_scene.as_ref(),
        &job.object_overlays,
        &job.selected_label_overlays,
        &job.instance_overlays,
    )
}

fn start_render(
    dispatch_id: u64,
    job: FrameJob,
    completed_tx: &mpsc::UnboundedSender<RenderCompletion>,
    stage_tx: &mpsc::UnboundedSender<u64>,
    palace_native: Option<PalaceNativeService>,
) {
    let completed_tx = completed_tx.clone();
    let mut stage = RenderStageRelease {
        dispatch_id,
        sender: stage_tx.clone(),
        released: false,
    };
    scoped_blocking(move || {
        let queue_ms = job.admitted_at.elapsed().as_secs_f64() * 1_000.0;
        let started = Instant::now();
        let result = match job.view {
            RenderView::Volume if job.render_work == VolumeRenderWork::Refine => {
                let session = job
                    .prepared_scene
                    .as_ref()
                    .and_then(|cell| cell.get())
                    .and_then(|prepared| prepared.as_ref().ok())
                    .map(|prepared| prepared.session.clone())
                    .unwrap_or_else(|| job.captured_session.clone());
                {
                    refine_volume_frame(
                        session.as_ref(),
                        job.size,
                        job.controls,
                        palace_native.as_ref(),
                    )
                    .map(|refined| {
                        stage.release();
                        let is_final = refined.is_final();
                        RenderOutput::Refinement(RenderedRefinement {
                            render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            renderer: if is_final {
                                "palace-vulkan-refine-final"
                            } else {
                                "palace-vulkan-refine-preview"
                            },
                            progress: if is_final { "final" } else { "preview" },
                            native_timings: refined.timings,
                            queue_ms,
                        })
                    })
                }
            }
            RenderView::Volume => {
                let prepare_started = Instant::now();
                let prepared = if let Some(cell) = &job.prepared_scene {
                    cell.get_or_init(|| prepare_volume_scene(&job)).clone()
                } else {
                    prepare_volume_scene(&job)
                };
                prepared
                    .and_then(|prepared| {
                        let prepare_ms = prepare_started.elapsed().as_secs_f64() * 1_000.0;
                        render_volume_frame(
                            prepared.session.as_ref(),
                            &job.root,
                            job.size,
                            job.controls,
                            &prepared.markers,
                            palace_native.as_ref(),
                            match job.render_work {
                                VolumeRenderWork::Present(intent) => intent,
                                VolumeRenderWork::Refine => unreachable!(),
                            },
                            job.wants_depth,
                            match job.render_work {
                                VolumeRenderWork::Present(VolumeRenderIntent::Interactive)
                                    if job.lossy_interactive =>
                                {
                                    VolumeImageCodec::LossyWebp
                                }
                                VolumeRenderWork::Present(VolumeRenderIntent::Interactive) => {
                                    VolumeImageCodec::LosslessWebp
                                }
                                VolumeRenderWork::Present(
                                    VolumeRenderIntent::Settled | VolumeRenderIntent::Final,
                                ) => VolumeImageCodec::LosslessWebp,
                                VolumeRenderWork::Refine => unreachable!(),
                            },
                            &mut stage,
                        )
                        .map(|frame| {
                            (
                                frame,
                                prepared.markers.shown(),
                                prepared.markers.total(),
                                prepare_ms,
                            )
                        })
                    })
                    .map(|(frame, objects_shown, objects_total, prepare_ms)| {
                        RenderOutput::Volume(RenderedFrame {
                            png: frame.png,
                            mime_type: frame.mime_type,
                            codec: frame.codec.wire_codec(),
                            ray_distance_pfm: frame.ray_distance_pfm,
                            render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            objects_shown,
                            objects_total,
                            renderer: frame.renderer,
                            progress: if frame.renderer == "palace-vulkan-preview" {
                                "preview"
                            } else {
                                "final"
                            },
                            prepare_ms,
                            annotation_projection_ms: frame.annotation_projection_ms,
                            native_timings: frame.native_timings,
                            portable_gpu_ms: frame.portable_gpu_ms,
                            attachment_ms: frame.attachment_ms,
                            overlay_ms: frame.overlay_ms,
                            encode_ms: frame.encode_ms,
                            queue_ms,
                            session_prepare_ms: job.session_prepare_ms,
                            cache: frame.cache,
                            portable_phases: frame.portable_phases,
                        })
                    })
            }
            RenderView::Orthogonal => {
                // Select a level from pane size and 2D zoom, then slice the whole base layer on
                // the CPU. Palace's Vulkan slicer remains the fallback for unsupported stores.
                let session = job
                    .captured_session
                    .clone()
                    .ok_or_else(|| "frame has no captured image recipe".to_owned())
                    .and_then(|mut session| {
                        if let Some(scene) = &job.movie_scene {
                            movie_job::apply_scene(&mut session, scene)?;
                        }
                        Ok(session)
                    });
                let calibration = session
                    .as_ref()
                    .ok()
                    .and_then(|session| session.spatial_calibration().ok())
                    .unwrap_or(([1.0; 3], [None, None, None]));
                let time = session
                    .as_ref()
                    .ok()
                    .map(|session| (session.timepoint(), session.timepoint_count()))
                    .unwrap_or((0, 1));
                let portable = session.and_then(|session| {
                    portable_orthogonal_slice_pngs_for_view(
                        &session,
                        job.crosshair,
                        [job.size.width, job.size.height],
                        job.slice_zooms,
                        job.controls.focus_xyz,
                    )
                });
                match portable {
                    Ok((png, slices)) => Ok(RenderOutput::Orthogonal(RenderedOrthogonal {
                        png,
                        voxel_shape_xyz: slices.voxel_shape_xyz,
                        crosshair_xyz: slices.crosshair_xyz,
                        pyramid_levels: Some(slices.levels),
                        viewport: true,
                        pyramid_shapes_xyz: slices.pyramid_shapes_xyz,
                        voxel_spacing_xyz: calibration.0,
                        spatial_units_xyz: calibration.1.clone(),
                        timepoint: time.0,
                        timepoint_count: time.1,
                        queue_ms,
                        session_prepare_ms: job.session_prepare_ms,
                        render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                    })),
                    // Over the per-view decode budget: the Vulkan slicer would read even more.
                    Err(portable_error)
                        if is_unrenderable(&portable_error)
                            || job.captured_session.as_ref().is_some_and(
                                newvolim_portable::comparison_slice::needs_common_frame,
                            ) =>
                    {
                        Err(portable_error)
                    }
                    Err(portable_error) => dataset_xyz_extent(&job.root).and_then(|shape| {
                        let requested = job
                            .crosshair
                            .unwrap_or(std::array::from_fn(|axis| shape[axis] / 2));
                        let crosshair =
                            std::array::from_fn(|axis| requested[axis].min(shape[axis] - 1));
                        render_local_zarr_orthogonal_at_png(
                            job.root,
                            job.size,
                            [crosshair[2], crosshair[1], crosshair[0]],
                        )
                        .map_err(|error| format!("{error} (portable slices: {portable_error})"))
                        .map(|png| {
                            RenderOutput::Orthogonal(RenderedOrthogonal {
                                png,
                                voxel_shape_xyz: shape,
                                crosshair_xyz: crosshair,
                                pyramid_levels: None,
                                viewport: false,
                                pyramid_shapes_xyz: Vec::new(),
                                voxel_spacing_xyz: calibration.0,
                                spatial_units_xyz: calibration.1.clone(),
                                timepoint: time.0,
                                timepoint_count: time.1,
                                queue_ms,
                                session_prepare_ms: job.session_prepare_ms,
                                render_ms: started.elapsed().as_secs_f64() * 1_000.0,
                            })
                        })
                    }),
                }
            }
        };
        let _ = completed_tx.send(RenderCompletion {
            dispatch_id,
            response: job.response,
            result,
        });
    });
}

fn dataset_xyz_extent(root: &Path) -> Result<[u32; 3], String> {
    let metadata = read_dataset_metadata(root).map_err(|error| error.to_string())?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| "dataset has no OME-NGFF multiscale".to_owned())?;
    let level = multiscale
        .datasets
        .first()
        .ok_or_else(|| "multiscale has no dataset level".to_owned())?;
    let array = read_array_info(root, &level.path).map_err(|error| error.to_string())?;
    let mut xyz = [0_u32; 3];
    for (output_axis, name) in ["x", "y", "z"].into_iter().enumerate() {
        let input_axis = multiscale
            .axes
            .iter()
            .position(|axis| axis.name.eq_ignore_ascii_case(name));
        if name == "z" && input_axis.is_none() {
            xyz[output_axis] = 1;
            continue;
        }
        let input_axis = input_axis.ok_or_else(|| format!("multiscale is missing {name} axis"))?;
        xyz[output_axis] = array
            .shape
            .get(input_axis)
            .copied()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value != 0)
            .ok_or_else(|| format!("{name} axis does not have a nonzero u32 extent"))?;
    }
    Ok(xyz)
}

#[derive(Default)]
struct PendingJobs {
    by_session: HashMap<SessionId, FrameJob>,
    order: VecDeque<SessionId>,
}

/// Admit a frame as the one newest pending request for its session. Existing sessions retain
/// their FIFO turn; a new session is rejected once the fixed cross-client queue is full.
fn admit_pending(pending: &mut PendingJobs, job: FrameJob) {
    let session_id = job.session_id;
    if let Some(existing) = pending.by_session.get(&session_id) {
        if job.request_generation < existing.request_generation {
            let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
            return;
        }
        // Background convergence may never displace an already queued presentation. Conversely,
        // any fresh camera presentation replaces refinement immediately.
        if job.render_work == VolumeRenderWork::Refine
            && existing.render_work != VolumeRenderWork::Refine
        {
            let _ = job.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
            return;
        }
    }
    if let Some(replaced) = pending.by_session.remove(&session_id) {
        pending.by_session.insert(session_id, job);
        let _ = replaced.response.send(Err(SUPERSEDED_MESSAGE.to_owned()));
    } else if pending.by_session.len() < MAX_PENDING_SESSIONS {
        pending.by_session.insert(session_id, job);
        pending.order.push_back(session_id);
    } else {
        let _ = job
            .response
            .send(Err(PENDING_SESSION_LIMIT_MESSAGE.to_owned()));
    }
}

impl PendingJobs {
    fn close(&mut self, session_id: SessionId) {
        self.order.retain(|queued| *queued != session_id);
        if let Some(job) = self.by_session.remove(&session_id) {
            let _ = job.response.send(Err(SESSION_CLOSED_MESSAGE.to_owned()));
        }
    }

    fn take_next(&mut self) -> Option<FrameJob> {
        let position = self
            .order
            .iter()
            .position(|session| {
                matches!(
                    self.by_session.get(session).map(|job| job.render_work),
                    Some(VolumeRenderWork::Present(VolumeRenderIntent::Interactive))
                )
            })
            .or_else(|| {
                self.order.iter().position(|session| {
                    self.by_session
                        .get(session)
                        .is_some_and(|job| job.render_work != VolumeRenderWork::Refine)
                })
            })
            .unwrap_or(0);
        let session_id = self.order.remove(position)?;
        self.by_session.remove(&session_id)
    }
}

fn validate_frame_extent(width: u32, height: u32) -> Result<(), String> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "requested frame is {pixels} pixels; limit is {MAX_FRAME_PIXELS}"
        ));
    }
    Ok(())
}

/// Bound aggregate renderer output before a request enters the single Palace queue. An
/// orthogonal reply contains three independently allocated PNG frames, so treating it as one
/// frame would let a client bypass the same memory/backpressure limit applied to volume views.
fn validate_render_extent(width: u32, height: u32, view: RenderView) -> Result<(), String> {
    if view == RenderView::Volume {
        return validate_frame_extent(width, height);
    }
    let multiplier = match view {
        RenderView::Volume => 1,
        RenderView::Orthogonal => 3,
    };
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(multiplier))
        .ok_or_else(|| {
            "requested frame dimensions overflow the aggregate pixel budget".to_owned()
        })?;
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "requested {view:?} output is {pixels} pixels; aggregate limit is {MAX_FRAME_PIXELS}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;

    fn test_catalog(
        datasets: HashMap<String, PathBuf>,
        overlays: HashMap<String, PathBuf>,
    ) -> Arc<RwLock<Arc<LiveCatalogSnapshot>>> {
        let identity = CatalogIdentityIndex::build(&datasets, &overlays).unwrap_or_default();
        Arc::new(RwLock::new(Arc::new(LiveCatalogSnapshot {
            identity,
            datasets,
            overlays,
            ..Default::default()
        })))
    }

    #[test]
    fn catalog_readers_observe_one_complete_snapshot_generation() {
        fn snapshot(generation: u64) -> Arc<LiveCatalogSnapshot> {
            let name = format!("dataset-{generation}");
            let image = PathBuf::from(format!("/image/{generation}"));
            let overlay = PathBuf::from(format!("/overlay/{generation}"));
            let datasets = HashMap::from([(name.clone(), image)]);
            let overlays = HashMap::from([(name.clone(), overlay)]);
            Arc::new(LiveCatalogSnapshot {
                identity: CatalogIdentityIndex::default(),
                datasets,
                overlays,
                fingerprints: HashMap::from([(name, format!("fingerprint-{generation}"))]),
                revision: generation,
                ..Default::default()
            })
        }

        fn assert_complete(snapshot: &LiveCatalogSnapshot) {
            let generation = snapshot.revision;
            let name = format!("dataset-{generation}");
            assert_eq!(
                snapshot.datasets.get(&name),
                Some(&PathBuf::from(format!("/image/{generation}")))
            );
            assert_eq!(
                snapshot.overlays.get(&name),
                Some(&PathBuf::from(format!("/overlay/{generation}")))
            );
            assert_eq!(
                snapshot.fingerprints.get(&name),
                Some(&format!("fingerprint-{generation}"))
            );
            assert_eq!(snapshot.datasets.len(), 1);
            assert_eq!(snapshot.overlays.len(), 1);
            assert_eq!(snapshot.fingerprints.len(), 1);
        }

        let catalog = Arc::new(RwLock::new(snapshot(1)));
        let barrier = Arc::new(std::sync::Barrier::new(5));
        let readers = (0..4)
            .map(|_| {
                let catalog = catalog.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..256 {
                        let published = catalog.read().unwrap().clone();
                        assert_complete(&published);
                        std::thread::yield_now();
                    }
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        for generation in 2..=128 {
            *catalog.write().unwrap() = snapshot(generation);
            std::thread::yield_now();
        }
        for reader in readers {
            reader.join().unwrap();
        }
    }

    #[test]
    fn catalog_identity_index_resolves_legacy_and_opaque_ids_to_one_record() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("cells.ome.zarr");
        let overlay = temporary.path().join("cells.features.ome.zarr");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&overlay).unwrap();
        let index = CatalogIdentityIndex::build(
            &HashMap::from([("cells".to_owned(), root.clone())]),
            &HashMap::from([("cells".to_owned(), overlay.clone())]),
        )
        .unwrap();
        let id = index.legacy_routes.get("cells").unwrap();
        let (legacy_name, image_root, feature_root) = index.by_id.get(id).unwrap();
        assert_eq!(legacy_name, "cells");
        assert_eq!(image_root, &root);
        assert_eq!(feature_root, &overlay);
        assert_eq!(id, &dataset_identity::stable_dataset_id(&root).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn catalog_identity_accepts_two_routes_to_the_same_symlinked_store() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let target = temporary.path().join("cells.ome.zarr");
        std::fs::create_dir(&target).unwrap();
        let first = temporary.path().join("first.ome.zarr");
        let second = temporary.path().join("second.ome.zarr");
        symlink(&target, &first).unwrap();
        symlink(&target, &second).unwrap();

        let index = CatalogIdentityIndex::build(
            &HashMap::from([("first".to_owned(), first), ("second".to_owned(), second)]),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(index.legacy_routes["first"], index.legacy_routes["second"]);
        assert_eq!(index.by_id.len(), 1);
        assert_eq!(index.by_id.values().next().unwrap().1, target);
    }

    fn discover_test_registry(
        root: &Path,
    ) -> (
        HashMap<String, PathBuf>,
        HashMap<String, PathBuf>,
        PlateCatalog,
    ) {
        let root = root.canonicalize().unwrap();
        let policy = LocalSourcePolicy::new([root.clone()]).unwrap();
        let config = RegistryConfig {
            sources: vec![CatalogSourceConfig {
                id: "test".into(),
                display_name: "Test".into(),
                root: Some(root),
                writable: true,
            }],
            policy,
            ..Default::default()
        };
        let (datasets, overlays, plates, _) = build_incremental_registry(&config, true).unwrap();
        (datasets, overlays, plates)
    }

    fn write_placement_test_store(
        root: &std::path::Path,
        channels: usize,
        levels: usize,
        spacing: [f64; 3],
    ) {
        use serde_json::json;
        use std::fs;
        fs::create_dir_all(root).unwrap();
        let datasets=(0..levels).map(|l|json!({"path":l.to_string(),"coordinateTransformations":[{"type":"scale","scale":[1.,spacing[2],spacing[1]*(1<<l) as f64,spacing[0]*(1<<l) as f64]}]})).collect::<Vec<_>>();
        let metadata = json!({"zarr_format":3,"node_type":"group","attributes":{
            "multiscales":[{"version":"0.4","axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":datasets}],
            "omero":{"channels":(0..channels).map(|_|json!({"active":true,"window":{"start":0,"end":4000,"min":0,"max":65535}})).collect::<Vec<_>>()}
        }});
        fs::write(
            root.join("zarr.json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        for level in 0..levels {
            let side = 8 >> level;
            let array = root.join(level.to_string());
            fs::create_dir_all(&array).unwrap();
            let md = json!({"zarr_format":3,"node_type":"array","shape":[channels,4,side,side],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,4,side,side]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}});
            fs::write(array.join("zarr.json"), serde_json::to_vec(&md).unwrap()).unwrap();
            for channel in 0..channels {
                let directory = array.join(format!("c/{channel}/0/0"));
                fs::create_dir_all(&directory).unwrap();
                let mut values = Vec::new();
                for _z in 0..4 {
                    for y in 0..side {
                        for x in 0..side {
                            let v = 1000 + 200 * if channel == 0 { x } else { y };
                            values.extend_from_slice(&(v as u16).to_le_bytes());
                        }
                    }
                }
                fs::write(directory.join("0"), values).unwrap();
            }
        }
    }

    #[test]
    fn prepared_scene_builder_preserves_the_published_session_recipe() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("image.zarr");
        write_placement_test_store(&root, 1, 1, [1.0; 3]);
        let sessions = SessionStore::default();
        let session = sessions.session_for("image", &root).unwrap();
        let expected = session.layer_channels();
        let annotations = AnnotationStore::default();
        let features = FeatureStore::default();
        let prepared = PreparedSceneBuilder {
            sessions: &sessions,
            annotations: &annotations,
            annotation_roots: &HashMap::new(),
            features: &features,
        }
        .prepare(Some(session), &root, None, &[], &[], &[])
        .unwrap();
        assert_eq!(prepared.session.unwrap().layer_channels(), expected);
        assert!(prepared.markers.points.is_empty());
        assert!(prepared.markers.segments.is_empty());
        assert!(prepared.markers.masks.is_empty());
    }

    #[test]
    fn request_scoped_recipes_and_captured_poses_are_independent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("image.zarr");
        write_placement_test_store(&root, 1, 1, [1., 2., 3.]);
        let store = SessionStore::default();
        let revision = store.revision_for("A", &root).unwrap();
        let open = |scope: &str| {
            REQUEST_VIEW_SCOPE.sync_scope(Some(scope.to_owned()), || {
                store
                    .add_layer("A", &root, "B", &root, &revision, "moving")
                    .unwrap();
                store.clone()
            })
        };
        let first = open("tab-one");
        let second = open("tab-two");
        let before = first.session_for("A", &root).unwrap();
        let pose =
            newvolim_protocol::RigidPlacement::new([0.5, 0.5, 0.5, 0.5], [7., 8., 9.]).unwrap();
        first
            .set_layer_placement(
                "A",
                &root,
                1,
                newvolim_protocol::ImageInstancePlacementEdit {
                    placement: pose,
                    source_revision: revision,
                    physical_unit: "micrometer".into(),
                },
            )
            .unwrap();
        assert_eq!(
            first.session_for("A", &root).unwrap().layer_channels()[1]
                .transform
                .placement,
            pose
        );
        assert!(second.session_for("A", &root).unwrap().layer_channels()[1]
            .transform
            .placement
            .is_identity());
        assert!(before.layer_channels()[1].transform.placement.is_identity());
        assert_eq!(
            store
                .session_for("A", &root)
                .unwrap()
                .layer_channels()
                .len(),
            1
        );
    }

    #[test]
    fn dataset_revision_cache_is_shared_by_view_scopes() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("image.zarr");
        std::fs::create_dir(&root).unwrap();
        let dataset = dataset_identity::stable_dataset_id(&root).unwrap().0;
        let store = SessionStore::default();
        store
            .revisions
            .lock()
            .unwrap()
            .insert(dataset.clone(), "known-content".into());
        let revision = REQUEST_VIEW_SCOPE.sync_scope(Some("tab-one".into()), || {
            store.revision_for(&dataset, &root)
        });
        assert_eq!(revision.unwrap(), "known-content");
        assert_eq!(store.revisions.lock().unwrap().len(), 1);
    }

    #[test]
    fn scoped_sessions_are_evicted_by_dataset_identity_even_when_root_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("old.zarr");
        let replacement = temp.path().join("replacement.zarr");
        write_placement_test_store(&old, 1, 1, [1.; 3]);
        write_placement_test_store(&replacement, 1, 1, [1.; 3]);
        let store = SessionStore::default();
        REQUEST_VIEW_SCOPE.sync_scope(Some("tab".into()), || {
            store.session_for("image", &old).unwrap();
        });
        let dataset = dataset_identity::stable_dataset_id(&old).unwrap();
        let session_key = format!("tab\0{dataset}");
        assert!(store.sessions.lock().unwrap().contains_key(&session_key));
        let (removed, _) = store.evict_dataset(dataset.as_str(), &replacement).unwrap();
        assert_eq!(removed, 1);
        assert!(!store.sessions.lock().unwrap().contains_key(&session_key));
    }

    #[test]
    fn session_reuse_proves_the_current_publication_revision() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("image.zarr");
        write_placement_test_store(&root, 1, 1, [1.; 3]);
        let store = SessionStore::default();
        let first = REQUEST_VIEW_SCOPE.sync_scope(Some("tab".into()), || {
            store.session_for("image", &root).unwrap()
        });
        let first_revision = first.layer_channels()[0].source_revision.clone();
        let dataset = dataset_identity::stable_dataset_id(&root).unwrap();
        store.dataset_versions.bump(dataset.as_str()).unwrap();
        store.revisions.lock().unwrap().remove("image");
        let second = REQUEST_VIEW_SCOPE.sync_scope(Some("tab".into()), || {
            store.session_for("image", &root).unwrap()
        });
        assert_ne!(second.layer_channels()[0].source_revision, first_revision);
    }

    #[test]
    fn same_path_fingerprint_change_is_a_new_publication() {
        let path = PathBuf::from("/dataset/image.zarr");
        let datasets = HashMap::from([("image".to_owned(), path)]);
        assert!(dataset_publication_changed(
            "image",
            &datasets,
            &datasets,
            &HashMap::from([("image".to_owned(), "revision-a".to_owned())]),
            &HashMap::from([("image".to_owned(), "revision-b".to_owned())]),
        ));
        assert!(!dataset_publication_changed(
            "image",
            &datasets,
            &datasets,
            &HashMap::from([("image".to_owned(), "revision-a".to_owned())]),
            &HashMap::from([("image".to_owned(), "revision-a".to_owned())]),
        ));
    }

    #[tokio::test]
    async fn atomic_comparison_restore_preserves_pose_when_a_source_revision_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a.zarr");
        let b = temp.path().join("b.zarr");
        write_placement_test_store(&a, 1, 1, [1., 2., 3.]);
        write_placement_test_store(&b, 1, 1, [2., 3., 4.]);
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("A".into(), a.clone()), ("B".into(), b.clone())]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let ra = state.sessions.revision_for("A", &a).unwrap();
        let rb = state.sessions.revision_for("B", &b).unwrap();
        let pose = newvolim_protocol::RigidPlacement::new([0.5; 4], [7., 8., 9.]).unwrap();
        let mut snapshot:newvolim_protocol::ViewerSnapshot=serde_json::from_value(serde_json::json!({"schemaVersion":2,"scene":{"camera":{"orientation":[0,0,0,1],"focusXyz":[4,4,2],"zoom":1,"projection":"orthographic"},"timepoint":0,"channels":[],"layers":[]},"imageInstances":[{"instanceId":"primary","datasetId":"A","sourceRevision":ra,"visible":true,"translationXyz":[0,0,0],"placement":newvolim_protocol::RigidPlacement::IDENTITY},{"instanceId":"moving","datasetId":"B","sourceRevision":rb,"visible":true,"translationXyz":[0,0,0],"placement":pose}]})).unwrap();
        let restored = restore_image_comparison(
            State(state.clone()),
            AxumPath("A".into()),
            Json(snapshot.clone()),
        )
        .await
        .unwrap();
        assert_eq!(restored.0[1].transform.placement, pose);
        let before = serde_json::to_value(
            state
                .sessions
                .session_for("A", &a)
                .unwrap()
                .layer_channels(),
        )
        .unwrap();
        snapshot.image_instances[1].source_revision = "wrong revision".into();
        snapshot.image_instances[1].placement = Some(newvolim_protocol::RigidPlacement::IDENTITY);
        let rejected =
            restore_image_comparison(State(state.clone()), AxumPath("A".into()), Json(snapshot))
                .await
                .err()
                .unwrap();
        assert_eq!(rejected.0, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::to_value(
                state
                    .sessions
                    .session_for("A", &a)
                    .unwrap()
                    .layer_channels()
            )
            .unwrap(),
            before
        );
    }

    fn test_services() -> (JobStore, AuthStore) {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "rozt-server-test-services-{}-{serial}",
            std::process::id()
        ));
        let jobs = JobStore::open(
            root.join("jobs"),
            128 * 1024 * 1024,
            1,
            0,
            None,
            3_600,
            0,
            1,
            128 * 1024 * 1024,
            0,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
        )
        .unwrap();
        let auth = AuthStore::open(&root.join("auth.sqlite3"), false, false, 1).unwrap();
        (jobs, auth)
    }

    fn test_uploads() -> UploadStore {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        UploadStore::open(std::env::temp_dir().join(format!(
            "rozt-server-test-uploads-{}-{serial}",
            std::process::id()
        )))
        .unwrap()
    }

    fn test_job(session_id: u64, response: oneshot::Sender<RenderResult>) -> FrameJob {
        test_job_with_work(
            session_id,
            VolumeRenderWork::Present(VolumeRenderIntent::Settled),
            response,
        )
    }

    fn test_job_with_work(
        session_id: u64,
        render_work: VolumeRenderWork,
        response: oneshot::Sender<RenderResult>,
    ) -> FrameJob {
        FrameJob {
            admitted_at: Instant::now(),
            request_generation: session_id,
            session_prepare_ms: 0.0,
            captured_session: None,
            prepared_scene: None,
            session_id: SessionId(session_id),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            annotation_roots: HashMap::new(),
            features: FeatureStore::default(),
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            instance_overlays: Vec::new(),
            movie_scene: None,
            root: PathBuf::from("/tmp/test.ome.zarr"),
            feature_root: PathBuf::from("/tmp/test.ome.zarr"),
            size: FrameSize::new(1, 1).unwrap(),
            controls: CameraControls::default(),
            render_work,
            wants_depth: false,
            lossy_interactive: false,
            view: RenderView::Volume,
            crosshair: None,
            slice_zooms: [1.0; 3],
            response,
        }
    }

    fn png_dimensions(png: &[u8]) -> [u32; 2] {
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() >= 24 && &png[12..16] == b"IHDR");
        [
            u32::from_be_bytes(png[16..20].try_into().unwrap()),
            u32::from_be_bytes(png[20..24].try_into().unwrap()),
        ]
    }

    #[test]
    fn zarr_revision_stops_at_array_metadata_instead_of_walking_chunks() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let array = root.path().join("0");
        std::fs::create_dir_all(array.join("c/0/0")).unwrap();
        std::fs::write(
            array.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[1],"attributes":{}}"#,
        )
        .unwrap();
        let chunk_metadata_lookalike = array.join("c/0/0/zarr.json");
        std::fs::write(&chunk_metadata_lookalike, b"first chunk payload").unwrap();
        let before = zarr_metadata_revision(root.path()).unwrap();
        std::fs::write(&chunk_metadata_lookalike, b"changed chunk payload").unwrap();
        assert_eq!(before, zarr_metadata_revision(root.path()).unwrap());
        // Editable collections are not part of immutable image calibration.
        let annotations = root.path().join("annotations/mylandmarks");
        std::fs::create_dir_all(&annotations).unwrap();
        std::fs::write(
            annotations.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"type":"geojson_annotations"}}"#,
        )
        .unwrap();
        assert_eq!(before, zarr_metadata_revision(root.path()).unwrap());
        std::fs::write(
            array.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[2],"attributes":{}}"#,
        )
        .unwrap();
        assert_ne!(before, zarr_metadata_revision(root.path()).unwrap());
    }

    #[test]
    fn plates_map_wells_to_datasets_and_their_tracking_overlays() {
        let allowed = tempfile::tempdir().unwrap();
        let plate = allowed.path().join("plate.ome.zarr");
        let image = plate.join("A/1/0");
        std::fs::create_dir_all(&image).unwrap();
        std::fs::write(
            plate.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"plate":{"name":"P","rows":[{"name":"A"}],"columns":[{"name":"1"},{"name":"2"}],"wells":[{"path":"A/1","rowIndex":0,"columnIndex":0}]}}}}"#,
        )
        .unwrap();
        std::fs::write(
            plate.join("A/1/zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"well":{"images":[{"path":"0"}]}}}}"#,
        )
        .unwrap();
        std::fs::write(
            image.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"multiscales":[{"datasets":[{"path":"0"}]}]}}}"#,
        )
        .unwrap();
        let overlay = allowed.path().join("results/A-1");
        std::fs::create_dir_all(overlay.join("tracking/cells")).unwrap();
        std::fs::write(
            overlay.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"overlay":{"version":1,"source":"../../plate.ome.zarr/A/1/0"}}}"#,
        )
        .unwrap();
        std::fs::write(
            overlay.join("tracking/cells/tracking-summary.json"),
            r#"{"counts":{"tracks":7,"detections":40},"outputs":{"detections":"objects.parquet"}}"#,
        )
        .unwrap();
        let (datasets, overlays, catalog) = discover_test_registry(allowed.path());
        assert_eq!(catalog.records.len(), 1);
        assert_eq!(catalog.records[0].summary.source_id, "test");
        assert_eq!(
            (
                catalog.records[0].summary.name.as_str(),
                catalog.records[0].summary.column_count
            ),
            ("P", 2)
        );
        let plate = plate_detail(&catalog.records[0], &datasets, &overlays);
        let field = &plate.wells[0].fields[0];
        assert_eq!(
            (plate.wells[0].row.as_str(), plate.wells[0].column.as_str()),
            ("A", "1")
        );
        assert_eq!(
            datasets[field.dataset.as_ref().unwrap()],
            image.canonicalize().unwrap()
        );
        assert_eq!(field.tracking.len(), 1);
        assert_eq!(
            (field.tracking[0].tracks, field.tracking[0].detections),
            (Some(7), Some(40))
        );
    }

    #[test]
    fn overlay_datasets_are_registered_beside_their_source_image() {
        let allowed = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let image = allowed.path().join("plate.ome.zarr/A/1/0");
        std::fs::create_dir_all(&image).unwrap();
        std::fs::write(
            image.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"multiscales":[{"datasets":[{"path":"0"}]}]}}}"#,
        )
        .unwrap();
        let foreign = outside.path().join("other.zarr");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(
            foreign.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let write_overlay = |path: &Path, source: &str| {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(
                path.join("zarr.json"),
                format!(r#"{{"zarr_format":3,"node_type":"group","attributes":{{"overlay":{{"version":1,"source":"{source}"}}}}}}"#),
            )
            .unwrap();
        };
        let good = allowed.path().join("results/A-1");
        write_overlay(&good, "../../plate.ome.zarr/A/1/0");
        // An overlay pointing outside the allowed roots is refused, not followed.
        write_overlay(
            &allowed.path().join("results/escape"),
            foreign.to_str().unwrap(),
        );
        let roots = vec![allowed.path().canonicalize().unwrap()];
        std::fs::create_dir_all(good.join("labels/cells")).unwrap();
        std::fs::write(
            good.join("labels/cells/.zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let policy = LocalSourcePolicy::new([allowed.path().to_owned()]).unwrap();
        let datasets = parse_dataset_registry(Vec::new(), roots.clone(), &[], &policy).unwrap();
        assert_eq!(
            datasets.len(),
            1,
            "an overlay and its labels are not images"
        );
        let (datasets, overlays, _) = discover_test_registry(allowed.path());
        assert_eq!(overlays.len(), 1);
        let (name, overlay_root) = overlays.iter().next().unwrap();
        assert_eq!(overlay_root, &good.canonicalize().unwrap());
        assert_eq!(datasets[name], image.canonicalize().unwrap());
        let sources = vec![CatalogSourceConfig {
            id: "test".into(),
            display_name: "Test".into(),
            root: Some(roots[0].clone()),
            writable: true,
        }];
        let entries = with_overlay_entries(
            dataset_list_entries(&datasets, &sources),
            &datasets,
            &overlays,
            &sources,
        );
        let overlay_entry = entries.iter().find(|e| &e.name == name).unwrap();
        assert_eq!(overlay_entry.path, ["results", "A-1"]);
        let image_name = overlay_entry.overlay_of.clone().unwrap();
        let image_entry = entries.iter().find(|e| e.name == image_name).unwrap();
        assert_eq!(image_entry.overlays, [name.clone()]);
    }

    #[test]
    fn dataset_directory_discovers_image_groups_recursively() {
        let root = tempfile::tempdir().unwrap();
        let direct = root.path().join("direct.zarr");
        let converted = root.path().join("nested/sample.ome.zarr/0");
        let label = direct.join("labels/cells");
        for directory in [&direct, &converted, &label] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(
            direct.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        std::fs::write(
            converted.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"multiscales":[{"datasets":[{"path":"0"}]}]}}}"#,
        )
        .unwrap();
        std::fs::write(
            label.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let policy = LocalSourcePolicy::new([root.path().to_owned()]).unwrap();
        let registry =
            parse_dataset_registry(Vec::new(), vec![root.path().to_owned()], &[], &policy).unwrap();

        assert_eq!(registry.len(), 2);
        assert_eq!(registry["direct"], direct.canonicalize().unwrap());
        assert_eq!(registry["nested-sample"], converted.canonicalize().unwrap());
        assert!(!registry.values().any(|path| path == &label));

        let source = CatalogSourceConfig {
            id: "test".into(),
            display_name: "Test".into(),
            root: Some(root.path().canonicalize().unwrap()),
            writable: true,
        };
        let unified = discover_catalog_source(&source, &CatalogIndex::default(), true).unwrap();
        assert_eq!(unified.datasets.len(), 2);
        assert!(unified.datasets.contains(&direct.canonicalize().unwrap()));
        assert!(unified
            .datasets
            .contains(&converted.canonicalize().unwrap()));
        assert!(!unified.datasets.contains(&label.canonicalize().unwrap()));
    }

    #[test]
    fn incremental_catalog_reuses_signed_subtrees_and_full_audit_finds_deep_changes() {
        let root = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let branch = root.path().join("experiment");
        let first = branch.join("first.ome.zarr");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(branch.join("nested")).unwrap();
        std::fs::write(
            first.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let source = CatalogSourceConfig {
            id: "test".into(),
            display_name: "Test".into(),
            root: Some(root.path().canonicalize().unwrap()),
            writable: true,
        };
        let index = CatalogIndex::open(Some(state.path())).unwrap();
        let initial = discover_catalog_source(&source, &index, false).unwrap();
        assert_eq!(initial.datasets, [first.canonicalize().unwrap()]);

        // A producer outside ROZT may alter a deep descendant without updating the immediate
        // source child's directory entry. Incremental scans intentionally trust that signed
        // subtree; the explicit full audit is the correctness escape hatch for such writers.
        let second = branch.join("nested/second.ome.zarr");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(
            second.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let incremental = discover_catalog_source(&source, &index, false).unwrap();
        assert_eq!(incremental.datasets, initial.datasets);
        let audited = discover_catalog_source(&source, &index, true).unwrap();
        assert_eq!(audited.datasets.len(), 2);
        assert!(audited.datasets.contains(&second.canonicalize().unwrap()));
    }

    #[test]
    fn ngff_node_classifier_is_shared_across_v2_v3_images_overlays_and_arrays() {
        let root = tempfile::tempdir().unwrap();
        let image_v2 = root.path().join("image-v2.ome.zarr");
        let image_v3 = root.path().join("image-v3.ome.zarr");
        let overlay = root.path().join("measurements.ome.zarr");
        let array = root.path().join("image-v3.ome.zarr/0");
        for directory in [&image_v2, &image_v3, &overlay, &array] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(
            image_v2.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        std::fs::write(
            image_v3.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"multiscales":[{"datasets":[{"path":"0"}]}]}}}"#,
        )
        .unwrap();
        std::fs::write(
            array.join("zarr.json"),
            r#"{"node_type":"array","attributes":{}}"#,
        )
        .unwrap();
        std::fs::write(
            overlay.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"overlay":{"version":1,"source":"../image-v2.ome.zarr"}}}"#,
        )
        .unwrap();

        assert!(matches!(
            NgffNodeClassifier::classify(&image_v2).unwrap().kind,
            NgffNodeKind::Image
        ));
        assert!(matches!(
            NgffNodeClassifier::classify(&image_v3).unwrap().kind,
            NgffNodeKind::Image
        ));
        assert!(matches!(
            NgffNodeClassifier::classify(&array).unwrap().kind,
            NgffNodeKind::Array
        ));
        let classified = NgffNodeClassifier::classify(&overlay).unwrap();
        let NgffNodeKind::Overlay {
            source: Some(source),
        } = classified.kind
        else {
            panic!("overlay was not classified")
        };
        assert_eq!(source, image_v2.canonicalize().unwrap());
    }

    #[test]
    #[ignore = "diagnostic for an explicitly supplied real catalog root"]
    fn unified_catalog_matches_legacy_discovery_on_requested_root() {
        let root = std::env::var_os("ROZT_CATALOG_COMPARE_ROOT")
            .map(PathBuf::from)
            .expect("set ROZT_CATALOG_COMPARE_ROOT");
        let root = root.canonicalize().unwrap();
        let policy = LocalSourcePolicy::new([root.clone()]).unwrap();
        let legacy = parse_dataset_registry(Vec::new(), vec![root.clone()], &[], &policy).unwrap();
        let source = CatalogSourceConfig {
            id: "compare".into(),
            display_name: "Compare".into(),
            root: Some(root),
            writable: false,
        };
        let unified = discover_catalog_source(&source, &CatalogIndex::default(), true).unwrap();
        let legacy_paths = legacy.values().cloned().collect::<HashSet<_>>();
        let unified_paths = unified.datasets.iter().cloned().collect::<HashSet<_>>();
        let missing = legacy_paths
            .difference(&unified_paths)
            .take(50)
            .collect::<Vec<_>>();
        assert_eq!(
            legacy_paths,
            unified_paths,
            "legacy={} unified={} first missing={missing:#?}",
            legacy_paths.len(),
            unified_paths.len()
        );
    }

    #[test]
    fn dataset_directory_does_not_expose_labels_inside_an_ome_container() {
        let root = tempfile::tempdir().unwrap();
        let container = root.path().join("sample.ome.zarr");
        let image = container.join("0");
        let label = container.join("labels/cells");
        std::fs::create_dir_all(&image).unwrap();
        std::fs::create_dir_all(&label).unwrap();
        std::fs::write(
            container.join("zarr.json"),
            r#"{"node_type":"group","attributes":{"ome":{"version":"0.5","bioformats2raw.layout":3}}}"#,
        )
        .unwrap();
        for group in [&image, &label] {
            std::fs::write(
                group.join("zarr.json"),
                r#"{"node_type":"group","attributes":{"ome":{"multiscales":[{"datasets":[{"path":"0"}]}]}}}"#,
            )
            .unwrap();
        }
        let policy = LocalSourcePolicy::new([root.path().to_owned()]).unwrap();
        let registry =
            parse_dataset_registry(Vec::new(), vec![root.path().to_owned()], &[], &policy).unwrap();
        assert_eq!(registry.len(), 1);
        assert_eq!(registry["sample"], image.canonicalize().unwrap());
        assert!(!registry.values().any(|path| path == &label));
    }

    #[test]
    fn explicit_dataset_alias_suppresses_its_discovered_name() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("sample.ome.zarr");
        std::fs::create_dir_all(&image).unwrap();
        std::fs::write(
            image.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let policy = LocalSourcePolicy::new([root.path().to_owned()]).unwrap();
        let registry = parse_dataset_registry(
            vec![format!("preferred={}", image.display())],
            vec![root.path().to_owned()],
            &[],
            &policy,
        )
        .unwrap();

        assert_eq!(registry.len(), 1);
        assert_eq!(registry["preferred"], image.canonicalize().unwrap());
    }

    #[test]
    fn overlapping_job_output_root_does_not_duplicate_discovered_datasets() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("sample.ome.zarr");
        std::fs::create_dir_all(&image).unwrap();
        std::fs::write(
            image.join(".zattrs"),
            r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
        let policy = LocalSourcePolicy::new([root.path().to_owned()]).unwrap();
        let output_root = JobOutputRoot {
            id: "results".into(),
            path: root.path().canonicalize().unwrap(),
            allow_symlinks: false,
        };
        let registry = parse_dataset_registry(
            Vec::new(),
            vec![root.path().to_owned()],
            &[output_root],
            &policy,
        )
        .unwrap();

        assert_eq!(registry.len(), 1);
        assert_eq!(registry["sample"], image.canonicalize().unwrap());
    }

    #[test]
    fn frame_budget_uses_wide_multiplication_and_rejects_excess() {
        assert!(validate_frame_extent(4_096, 4_096).is_ok());
        assert!(validate_frame_extent(u32::MAX, u32::MAX).is_err());
        assert!(validate_render_extent(2_000, 2_000, RenderView::Orthogonal).is_ok());
        assert!(validate_render_extent(4_096, 4_096, RenderView::Orthogonal).is_err());
    }

    #[test]
    fn authorized_fixture_extent_uses_declared_ngff_axis_order() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        assert_eq!(dataset_xyz_extent(&root).unwrap(), [128, 128, 32]);
    }

    #[test]
    fn socket_requests_parse_frames_and_channel_edits() {
        // Poses must decode through serde's buffered untagged socket envelope.
        let placed = serde_json::from_str::<SocketRequest>(
            r#"{
            "dataset":"cells3d","width":32,"height":24,"requestId":8,
            "instanceOverlays":[{"instanceId":"moving","sourceRevision":"rev1",
                "placement":{"rotationXyzw":[0.5,0.5,0.5,0.5],"translationXyz":[10,20,30]},
                "labels":[],"objects":[]}]
        }"#,
        )
        .unwrap();
        assert!(matches!(placed, SocketRequest::Frame(request)
            if request.instance_overlays.len()==1
                && request.instance_overlays[0].placement.translation_xyz==[10.,20.,30.]));
        let frame = serde_json::from_str::<SocketRequest>(
            r#"{"dataset":"cells3d","width":32,"height":24,"requestId":7,"zoom":1.5}"#,
        )
        .unwrap();
        assert!(
            matches!(frame, SocketRequest::Frame(request) if request.request_id == 7 && request.zoom == 1.5)
        );
        let edit = serde_json::from_str::<SocketRequest>(
            r#"{"dataset":"cells3d","requestId":9,"layerId":1,"channel":0,"state":{"enabled":true,"colorSrgb":[255,0,0],"windowStart":100,"windowEnd":4000,"opacity":0.5}}"#,
        )
        .unwrap();
        match edit {
            SocketRequest::Channel(request) => {
                assert_eq!(
                    (
                        request.request_id,
                        request.edit.layer_id,
                        request.edit.channel
                    ),
                    (9, 1, 0)
                );
                assert_eq!(request.edit.state.into_state().unwrap().opacity, 0.5);
            }
            SocketRequest::Frame(_) | SocketRequest::Visibility(_) => {
                panic!("a message carrying `state` is a channel edit")
            }
        }
        let hide = serde_json::from_str::<SocketRequest>(
            r#"{"dataset":"demo","requestId":4,"layerId":1,"visible":false}"#,
        )
        .unwrap();
        assert!(
            matches!(hide, SocketRequest::Visibility(ref request) if request.layer_id == 1 && !request.visible && request.request_id == 4),
            "a message carrying `visible` and `layerId` is a visibility edit"
        );
    }

    /// The store opens a dataset once, and a channel edit reaches the session every later frame
    /// snapshot is taken from.
    #[test]
    fn channel_edits_persist_in_the_dataset_session() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let store = SessionStore::default();
        let first = store.session_for("cells3d", &root).unwrap();
        let layers = first.layer_channels();
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].channels[0].opacity, 1.0);
        let edited = store
            .set_channel_state(
                "cells3d",
                &root,
                layers[0].layer_id,
                0,
                ChannelStateInput {
                    enabled: true,
                    color_srgb: [1, 2, 3],
                    window_start: 100.0,
                    window_end: 4000.0,
                    opacity: 0.25,
                    inverted: false,
                },
            )
            .unwrap();
        assert_eq!(edited[0].channels[0].opacity, 0.25);
        assert_eq!(edited[0].channels[0].color_srgb, [1, 2, 3]);
        // The earlier snapshot is unchanged; a new snapshot carries the edit.
        assert_eq!(first.layer_channels()[0].channels[0].opacity, 1.0);
        let again = store.session_for("cells3d", &root).unwrap();
        assert_eq!(again.layer_channels()[0].channels[0].opacity, 0.25);
        assert_eq!(store.sessions.lock().unwrap().len(), 1);
        assert!(store
            .set_channel_state(
                "cells3d",
                &root,
                layers[0].layer_id,
                5,
                ChannelStateInput {
                    enabled: true,
                    color_srgb: [0; 3],
                    window_start: 0.0,
                    window_end: 1.0,
                    opacity: 1.0,
                    inverted: false,
                }
            )
            .is_err());
    }

    #[test]
    fn a_registry_dataset_can_join_another_dataset_session_as_a_layer() {
        let cells = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let gradient = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/two-channel-gradient.ome.zarr");
        let store = SessionStore::default();
        let layers = store
            .add_layer(
                "cells3d",
                &cells,
                "gradient",
                &gradient,
                "gradient-revision",
                "comparison",
            )
            .unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1].channels.len(), 2);
        assert_eq!(layers[0].dataset_id, "cells3d");
        assert!(!layers[0].source_revision.is_empty());
        assert_eq!(layers[1].dataset_id, "gradient");
        assert_eq!(layers[1].source_revision, "gradient-revision");
        assert_eq!(layers[1].instance_id, "comparison");
        assert_eq!(
            store
                .session_for("cells3d", &cells)
                .unwrap()
                .layer_channels()
                .len(),
            2
        );
    }

    /// The browser packet, consumed exactly as the page consumes it — decoded from base64,
    /// nine bindings in the documented order, the packet's own WGSL, the packet's workgroup
    /// count, the output decoded as colour words then depth bits — renders the frame the
    /// desktop displays for the same session and camera, pixel for pixel.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn browser_scene_packet_reproduces_the_desktop_frame_on_the_local_adapter() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let store = SessionStore::default();
        let session = store.session_for("cells3d", &root).unwrap();
        let size = FrameSize::new(96, 64).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [12, -7],
            zoom: 1.3,
        }
        .validate()
        .unwrap();
        let packet = browser_scene_packet(&session, size, controls).unwrap();
        assert_eq!((packet.width, packet.height), (96, 64));
        assert_eq!(
            packet.output_words,
            96 * 64 * 2 + palace_wgpu::SCENE_TRACE_WORDS as u32
        );
        let words = |encoded: &str| -> Vec<u32> {
            STANDARD
                .decode(encoded)
                .unwrap()
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect()
        };

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            ..Default::default()
        }))
        .unwrap();
        let storage = |label: &str, words: &[u32], writable: bool| {
            let bytes = words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>();
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.len().max(4) as u64,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_DST
                    | if writable {
                        wgpu::BufferUsages::COPY_SRC
                    } else {
                        wgpu::BufferUsages::empty()
                    },
                mapped_at_creation: false,
            });
            if !bytes.is_empty() {
                queue.write_buffer(&buffer, 0, &bytes);
            }
            buffer
        };
        let pages: Vec<_> = packet
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| storage(&format!("page {index}"), &words(page), false))
            .collect();
        let scene_data = storage("scene data", &words(&packet.scene_data), false);
        let rays = storage("rays", &words(&packet.rays), false);
        let output = storage("output", &vec![0; packet.output_words as usize], true);
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(
            &uniform,
            0,
            &packet
                .params
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let requests = storage(
            "requests",
            &vec![u32::MAX; packet.request_capacity as usize],
            true,
        );
        let entry = |binding: u32, read_only: bool| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("browser scene layout"),
            entries: &[
                entry(0, true),
                entry(1, true),
                entry(2, true),
                entry(3, true),
                entry(4, true),
                entry(5, true),
                entry(6, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                entry(8, false),
            ],
        });
        fn bind(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry {
                binding,
                resource: buffer.as_entire_binding(),
            }
        }
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("browser scene group"),
            layout: &layout,
            entries: &[
                bind(0, &pages[0]),
                bind(1, &pages[1]),
                bind(2, &pages[2]),
                bind(3, &pages[3]),
                bind(4, &scene_data),
                bind(5, &rays),
                bind(6, &output),
                bind(7, &uniform),
                bind(8, &requests),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("browser scene shader"),
            source: wgpu::ShaderSource::Wgsl(packet.shader.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(packet.output_words) * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(packet.workgroups, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, u64::from(packet.output_words) * 4);
        queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        receiver.recv().unwrap().unwrap();
        let output_words = {
            let mapped = readback.slice(..).get_mapped_range().unwrap();
            mapped
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect::<Vec<_>>()
        };
        readback.unmap();
        let (frame, _) = palace_wgpu::scene_frame_from_output(96, 64, &output_words).unwrap();

        let desktop = scene_route_frame(
            &session,
            NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0; 3],
                extent_xyz: [1; 3],
                width: 96,
                height: 64,
                orbit_x: 12,
                orbit_y: -7,
                zoom: 1.3,
            },
        )
        .unwrap();
        assert_eq!(desktop.renderer, RouteRenderer::Demand);
        assert_eq!(
            frame.first_opacity_distance,
            desktop.attachments.first_opacity_distance
        );
        assert_eq!(frame.rgba, desktop.attachments.rgba);
        assert!(frame.first_opacity_distance.iter().any(|d| d.is_finite()));
    }

    /// The page dispatches the packet exactly as the test above does: the endpoint path, and
    /// the nine bindings in order.
    #[test]
    fn webview_dispatches_the_browser_scene_packet_with_the_documented_bindings() {
        let source = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/scene-webgpu.js"),
        )
        .unwrap();
        let start = source.find("async function dispatch(").unwrap();
        let body = &source[start..];
        let body = &body[..body.find("async function present(").unwrap_or(body.len())];
        // The page fetches a fitted camera plan and chunks, then expands the rays locally.
        let api = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/src/api.rs"),
        )
        .unwrap();
        for route in ["/portable/plan?", "/portable/chunks"] {
            assert!(api.contains(route), "the page does not name {route}");
        }
        let app = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/src/app.rs"),
        )
        .unwrap();
        assert!(app.contains("ray_words_for_plan(&plan)"));
        assert!(!app.contains("scene_rays_url("));
        let mut last = 0;
        for (binding, resource) in [
            (0, "pageBuffers[0]"),
            (1, "pageBuffers[1]"),
            (2, "pageBuffers[2]"),
            (3, "pageBuffers[3]"),
            (4, "sceneBuffer"),
            (5, "rayBuffer"),
            (6, "output"),
            (7, "uniform"),
            (8, "requests"),
        ] {
            let needle = format!("{{ binding: {binding}, resource: {{ buffer: {resource} }} }}");
            let at = body
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {needle}"));
            assert!(at > last, "binding {binding} is out of order");
            last = at;
        }
        assert!(body.contains("dispatchWorkgroups(workgroups)"));
        assert!(body.contains("window.newvolimSceneWebGpu.shader"));
    }

    /// A server volume frame is the portable route frame: its PFM decodes to exactly the depth
    /// `scene_route_frame` produces for the same session and camera, and the route is named.
    #[test]
    #[ignore = "requires a local WGPU adapter"]
    fn server_volume_frame_is_the_portable_route_frame() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let store = SessionStore::default();
        let session = store.session_for("cells3d", &root).unwrap();
        let size = FrameSize::new(48, 32).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [3, -2],
            zoom: 1.2,
        }
        .validate()
        .unwrap();
        let mut stage = RenderStageRelease::detached();
        let rendered = render_volume_frame(
            Some(&session),
            &root,
            size,
            controls,
            &MarkerSet::default(),
            None,
            VolumeRenderIntent::Settled,
            false,
            VolumeImageCodec::Png,
            &mut stage,
        )
        .unwrap();
        assert_eq!(rendered.renderer, "portable-demand");
        assert_eq!(png_dimensions(&rendered.png), [48, 32]);
        let pfm = rendered
            .ray_distance_pfm
            .expect("portable frames carry the paired depth");
        let header = b"Pf\n48 32\n-1.0\n";
        assert!(pfm.starts_with(header));
        let distances = pfm[header.len()..]
            .chunks_exact(4)
            .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect::<Vec<_>>()
            .chunks_exact(48)
            .rev()
            .flat_map(|row| row.to_vec())
            .collect::<Vec<_>>();
        let frame = scene_route_frame(
            &session,
            NativePortableDrawRequest {
                focus_xyz: None,
                orientation: None,
                origin_xyz: [0; 3],
                extent_xyz: [1; 3],
                width: 48,
                height: 32,
                orbit_x: 3,
                orbit_y: -2,
                zoom: 1.2,
            },
        )
        .unwrap();
        assert_eq!(distances, frame.attachments.first_opacity_distance);
        assert!(distances.iter().any(|distance| distance.is_finite()));
        // Without a session the same request is Palace's Vulkan frame, as before.
        let mut stage = RenderStageRelease::detached();
        let rendered = render_volume_frame(
            None,
            &root,
            size,
            controls,
            &MarkerSet::default(),
            None,
            VolumeRenderIntent::Settled,
            false,
            VolumeImageCodec::Png,
            &mut stage,
        )
        .unwrap();
        assert_eq!(rendered.renderer, "vulkan");
        assert!(rendered.ray_distance_pfm.is_some());
    }

    #[test]
    #[ignore = "requires local Vulkan"]
    fn native_palace_route_keeps_annotations_and_object_markers() {
        use newvolim_residency::points::{MarkerLayerStats, MarkerPoint, MaskVolume};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("native-overlays.zarr");
        write_placement_test_store(&root, 1, 1, [1., 2., 3.]);
        let store = SessionStore::default();
        let session = store.session_for("cells3d", &root).unwrap();
        let service = PalaceNativeService::start(PalaceNativeConfig::default()).unwrap();
        let size = FrameSize::new(64, 48).unwrap();
        let controls = CameraControls::default();
        let render = |session: &LocalSession, markers: &MarkerSet| {
            let mut stage = RenderStageRelease::detached();
            render_volume_frame(
                Some(session),
                &root,
                size,
                controls,
                markers,
                Some(&service),
                VolumeRenderIntent::Settled,
                false,
                VolumeImageCodec::Png,
                &mut stage,
            )
            .unwrap()
        };

        let baseline = render(&session, &MarkerSet::default());
        assert!(baseline.renderer.starts_with("palace-vulkan"));
        assert!(baseline.native_timings.is_some());

        let mut annotated = session.clone();
        for x in [0, 7] {
            for y in [0, 7] {
                for z in [0, 3] {
                    annotated
                        .add_point_annotation(format!("corner {x},{y},{z}"), [x, y, z])
                        .unwrap();
                }
            }
        }
        assert!(
            !palace_annotation_primitives(&annotated, &root, size, controls)
                .unwrap()
                .is_empty()
        );
        let annotation_frame = render(&annotated, &MarkerSet::default());
        assert!(annotation_frame.renderer.starts_with("palace-vulkan"));
        assert!(annotation_frame.native_timings.is_some());

        let marker_camera =
            newvolim_portable::routes::session_marker_camera(&session, controls).unwrap();
        let marker_position =
            std::array::from_fn(|axis| marker_camera.origin[axis] + marker_camera.forward[axis]);
        let markers = MarkerSet {
            layers: vec![MarkerLayerStats { total: 1, shown: 1 }],
            points: vec![MarkerPoint {
                position_zyx: marker_position,
                radius_world: 0.0,
                radius_pixels: 7.0,
                rgba: [0, 255, 0, 255],
            }],
            ..MarkerSet::default()
        };
        let marker_frame = render(&session, &markers);
        assert!(marker_frame.renderer.starts_with("palace-vulkan"));
        assert_ne!(marker_frame.png, baseline.png);
        assert!(marker_frame.ray_distance_pfm.is_none());
        assert_eq!(
            marker_frame.overlay_ms, 0.0,
            "point sphere stayed on the GPU path"
        );
        let empty_cpu_only_mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [1; 3],
            occupied_min_xyz: [0; 3],
            occupied_max_xyz: [0; 3],
            voxel_size_xyz: [1.0; 3],
            occupancy: Vec::new().into(),
            palette_indices: vec![0].into(),
            palette: Vec::new().into(),
            rgba: [0; 4],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let mut cpu_markers = markers.clone();
        cpu_markers.masks.push(empty_cpu_only_mask);
        let cpu_marker_frame = render(&session, &cpu_markers);
        assert!(
            cpu_marker_frame.overlay_ms > 0.0,
            "unsupported empty mask forced the exact CPU marker fallback"
        );
        assert_eq!(
            marker_frame.png, cpu_marker_frame.png,
            "GPU and CPU point-sphere compositors must agree exactly"
        );

        let mut mask_session = session.clone();
        let mut mask_channel = mask_session.palace_native_scalar_channel().unwrap().channel;
        mask_channel.opacity = 0.05;
        mask_session
            .set_channel_state(newvolim_scene::LayerId(0), 0, mask_channel)
            .unwrap();
        let mask_baseline = render(&mask_session, &MarkerSet::default());
        let mask = MaskVolume {
            cache_id: 1,
            placement: newvolim_protocol::RigidPlacement::new([0., 0., 0., 1.], [-0.5, -1.0, -1.5])
                .unwrap(),
            dimensions_xyz: [8, 8, 4],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [8, 8, 4],
            voxel_size_xyz: [1.0, 2.0, 3.0],
            occupancy: Vec::new().into(),
            palette_indices: vec![1; 8 * 8 * 4].into(),
            palette: vec![[0, 64, 255, 180]].into(),
            rgba: [0, 64, 255, 180],
            shaded: true,
            surface_only: true,
            exclude_volume_boundary: false,
        };
        let mask_frame = render(
            &mask_session,
            &MarkerSet {
                masks: vec![mask.clone()],
                ..MarkerSet::default()
            },
        );
        assert!(mask_frame.renderer.starts_with("palace-vulkan"));
        assert_ne!(mask_frame.png, mask_baseline.png);
        assert_eq!(mask_frame.overlay_ms, 0.0, "mask stayed on the GPU path");
        let warm_mask_frame = render(
            &mask_session,
            &MarkerSet {
                masks: vec![mask.clone()],
                ..MarkerSet::default()
            },
        );
        assert_ne!(warm_mask_frame.png, mask_baseline.png);
        let mixed_frame = render(
            &mask_session,
            &MarkerSet {
                points: markers.points.clone(),
                masks: vec![mask.clone()],
                ..MarkerSet::default()
            },
        );
        let mut cpu_mixed_mask = mask.clone();
        cpu_mixed_mask.cache_id = 0;
        let cpu_mixed_frame = render(
            &mask_session,
            &MarkerSet {
                points: markers.points.clone(),
                masks: vec![cpu_mixed_mask],
                ..MarkerSet::default()
            },
        );
        assert!(cpu_mixed_frame.overlay_ms > 0.0);
        assert!(
            mixed_frame.overlay_ms > 0.0,
            "mixed masks and points retain exact CPU depth ordering"
        );
        assert_eq!(mixed_frame.png, cpu_mixed_frame.png);
        let mut uncached_mask = mask;
        uncached_mask.cache_id = 0;
        let cpu_mask_frame = render(
            &mask_session,
            &MarkerSet {
                masks: vec![uncached_mask],
                ..MarkerSet::default()
            },
        );
        eprintln!(
            "categorical mask compositor: cold GPU {:.2} ms, warm GPU {:.2} ms + overlay {:.2} ms; CPU worker {:.2} ms + overlay {:.2} ms",
            mask_frame.portable_gpu_ms,
            warm_mask_frame.portable_gpu_ms,
            warm_mask_frame.overlay_ms,
            cpu_mask_frame.portable_gpu_ms,
            cpu_mask_frame.overlay_ms,
        );
        assert!(
            cpu_mask_frame.overlay_ms > 0.0,
            "zero-id mask used CPU fallback"
        );
        assert_eq!(
            warm_mask_frame.png, cpu_mask_frame.png,
            "GPU and CPU categorical mask compositors must agree exactly"
        );

        let moving_root = temp.path().join("native-secondary.zarr");
        write_placement_test_store(&moving_root, 1, 1, [1., 2., 3.]);
        let mut placed = session.clone();
        let moving = placed
            .add_portable_image_layer_with_identity(
                &moving_root,
                "moving".into(),
                "moving-r1".into(),
            )
            .unwrap();
        placed
            .set_layer_visible(newvolim_scene::LayerId(0), false)
            .unwrap();
        placed
            .set_image_layer_placement(
                moving,
                newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [3., 0., 0.]).unwrap(),
            )
            .unwrap();
        let placed_frame = render(&placed, &MarkerSet::default());
        assert!(placed_frame.renderer.starts_with("palace-vulkan"));
        assert_ne!(placed_frame.png, baseline.png);

        let multi_root = temp.path().join("native-four-channel.zarr");
        write_placement_test_store(&multi_root, 4, 1, [1., 2., 3.]);
        let mut multi_session = store.session_for("four-channel", &multi_root).unwrap();
        for (index, color) in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]
            .into_iter()
            .enumerate()
        {
            let mut channel = multi_session.palace_native_scalar_channels().unwrap()[index]
                .channel
                .clone();
            channel.color_srgb = color;
            channel.opacity = 0.04;
            multi_session
                .set_channel_state(newvolim_scene::LayerId(0), index, channel)
                .unwrap();
        }
        let render_multi = |session: &LocalSession| {
            for _ in 0..16 {
                let mut stage = RenderStageRelease::detached();
                let frame = render_volume_frame(
                    Some(session),
                    &multi_root,
                    size,
                    controls,
                    &MarkerSet::default(),
                    Some(&service),
                    VolumeRenderIntent::Settled,
                    false,
                    VolumeImageCodec::Png,
                    &mut stage,
                )
                .unwrap();
                if frame.renderer == "palace-vulkan-final" {
                    return frame;
                }
            }
            panic!("multi-channel Palace frame did not converge")
        };
        let multi_frame = render_multi(&multi_session);
        assert!(multi_frame.native_timings.is_some());
        for index in 0..4 {
            let mut without_channel = multi_session.clone();
            let mut channel = without_channel.palace_native_scalar_channels().unwrap()[index]
                .channel
                .clone();
            channel.enabled = false;
            without_channel
                .set_channel_state(newvolim_scene::LayerId(0), index, channel)
                .unwrap();
            let frame = render_multi(&without_channel);
            assert!(frame.renderer.starts_with("palace-vulkan"));
            assert_ne!(
                multi_frame.png, frame.png,
                "channel {index} must affect native compositing"
            );
        }

        let aligned_root = temp.path().join("native-aligned-secondary.zarr");
        write_placement_test_store(&aligned_root, 1, 1, [1., 2., 3.]);
        let mut aligned_scene = session.clone();
        let aligned_id = aligned_scene
            .add_portable_image_layer_with_identity(
                &aligned_root,
                "aligned".into(),
                "aligned-r1".into(),
            )
            .unwrap();
        let mut aligned_channel = aligned_scene.palace_native_scalar_channels().unwrap()[1]
            .channel
            .clone();
        aligned_channel.color_srgb = [0, 255, 0];
        aligned_scene
            .set_channel_state(aligned_id, 0, aligned_channel)
            .unwrap();
        let mut primary_channel = aligned_scene.palace_native_scalar_channels().unwrap()[0]
            .channel
            .clone();
        primary_channel.opacity = 0.1;
        aligned_scene
            .set_channel_state(newvolim_scene::LayerId(0), 0, primary_channel)
            .unwrap();
        let sources = aligned_scene.palace_native_scalar_channels().unwrap();
        assert_eq!(sources.len(), 2);
        assert_ne!(sources[0].root, sources[1].root);
        let aligned_frame = render(&aligned_scene, &MarkerSet::default());
        assert!(aligned_frame.renderer.starts_with("palace-vulkan"));
        let mut independently_placed = aligned_scene.clone();
        independently_placed
            .set_image_layer_placement(
                aligned_id,
                newvolim_scene::RigidPlacement::new(
                    [0.0, 0.0, 0.382_683_43, 0.923_879_5],
                    [3.0, -2.0, 0.0],
                )
                .unwrap(),
            )
            .unwrap();
        let placed_sources = independently_placed
            .palace_native_scalar_channels()
            .expect("matched pyramids with independent rigid placements stay native");
        assert_eq!(placed_sources.len(), 2);
        assert_ne!(placed_sources[0].placement, placed_sources[1].placement);
        let independently_placed_frame = render(&independently_placed, &MarkerSet::default());
        assert!(independently_placed_frame
            .renderer
            .starts_with("palace-vulkan"));
        let warm_independently_placed_frame = render(&independently_placed, &MarkerSet::default());
        assert_eq!(
            independently_placed_frame.png, warm_independently_placed_frame.png,
            "a warm independently placed scene must preserve its pixels"
        );
        assert_ne!(
            aligned_frame.png, independently_placed_frame.png,
            "the second source's rigid placement must affect native compositing"
        );
        eprintln!(
            "two-source native scene: co-registered worker {:.2} ms; independently placed cold {:.2} ms, warm {:.2} ms",
            aligned_frame.portable_gpu_ms,
            independently_placed_frame.portable_gpu_ms,
            warm_independently_placed_frame.portable_gpu_ms,
        );
        let mut aligned_hidden = aligned_scene.clone();
        aligned_hidden.set_layer_visible(aligned_id, false).unwrap();
        let aligned_hidden_frame = render(&aligned_hidden, &MarkerSet::default());
        assert_ne!(aligned_frame.png, aligned_hidden_frame.png);
        drop(service);
        std::thread::sleep(Duration::from_millis(100));
    }

    #[test]
    fn fixture_volume_response_carries_the_paired_palace_depth_attachment() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr");
        let size = FrameSize::new(32, 24).unwrap();
        let attachments =
            render_local_zarr_with_camera_attachments(root, size, CameraControls::default())
                .unwrap();
        // The header alone is not the contract. A surface that is entirely `+infinity` encodes
        // to a perfectly valid PFM, and that is exactly what every real dataset produced until
        // the raycaster recorded a NaN `t` on saturation; the header check passed throughout.
        let depth = attachments
            .ray_distance()
            .expect("Palace volume response must carry a paired first-opacity surface");
        let finite = depth
            .distances()
            .iter()
            .filter(|distance| distance.is_finite())
            .count();
        assert!(
            finite > 0,
            "the fixture paints volume, so its first-opacity surface must have finite distances"
        );
        assert!(depth
            .distances()
            .iter()
            .all(|d| (d.is_finite() && *d >= 0.0) || *d == f32::INFINITY));
        let (png, ray_distance_pfm) = palace_png::encode_attachments(&attachments).into_parts();
        let ray_distance_pfm = ray_distance_pfm.expect("Palace volume response must carry PFM");
        assert_eq!(png_dimensions(&png), [32, 24]);
        assert!(ray_distance_pfm.starts_with(b"Pf\n32 24\n-1.0\n"));
    }

    #[test]
    fn frame_request_requires_a_named_dataset_and_defaults_camera_controls() {
        let legacy: FrameRequest =
            serde_json::from_str(r#"{"dataset":"cells3d","width":32,"height":24}"#).unwrap();
        assert_eq!(legacy.dataset, "cells3d");
        assert_eq!((legacy.orbit_x, legacy.orbit_y, legacy.zoom), (0, 0, 1.0));

        let controlled: FrameRequest = serde_json::from_str(
            r#"{"dataset":"cells3d","width":32,"height":24,"orbitX":11,"orbitY":-7,"zoom":1.5}"#,
        )
        .unwrap();
        assert_eq!(
            (controlled.orbit_x, controlled.orbit_y, controlled.zoom),
            (11, -7, 1.5)
        );
        assert_eq!(controlled.request_id, 0);

        let quaternion: FrameRequest = serde_json::from_str(
            r#"{"dataset":"cells3d","width":32,"height":24,"orientation":[0,-0.47942555,0,0.87758255]}"#,
        )
        .unwrap();
        assert!(quaternion.orientation.is_some());
        assert!(CameraControls {
            focus_xyz: None,
            orientation: quaternion.orientation,
            orbit_delta: [0, 0],
            zoom: 1.0,
        }
        .validate()
        .is_ok());
        assert!(parse_orientation_query(Some("0,-0.47942555,0,0.87758255")).is_ok());
        assert!(parse_orientation_query(Some("0,0,0")).is_err());

        let focused: FrameRequest = serde_json::from_str(
            r#"{"dataset":"cells3d","width":32,"height":24,"focusXyz":[0.25,0.5,0.75]}"#,
        )
        .unwrap();
        assert_eq!(focused.focus_xyz, Some([0.25, 0.5, 0.75]));
        assert_eq!(
            parse_focus_query(Some("0.25,0.5,0.75")).unwrap(),
            focused.focus_xyz
        );
        assert!(parse_focus_query(Some("1.01,0.5,0.5")).is_err());
        assert!(CameraControls {
            focus_xyz: None,
            orientation: Some([0.0; 4]),
            orbit_delta: [0, 0],
            zoom: 1.0,
        }
        .validate()
        .is_err());

        let socket_request: FrameRequest =
            serde_json::from_str(r#"{"dataset":"cells3d","width":32,"height":24,"requestId":73}"#)
                .unwrap();
        assert_eq!(socket_request.request_id, 73);
        let orthogonal: FrameRequest = serde_json::from_str(
            r#"{"dataset":"cells3d","width":32,"height":24,"view":"orthogonal","x":5,"y":6,"z":7}"#,
        )
        .unwrap();
        assert_eq!(orthogonal.view, RenderView::Orthogonal);
        assert_eq!(
            orthogonal.x.zip(orthogonal.y).zip(orthogonal.z),
            Some(((5, 6), 7))
        );
        assert!(serde_json::from_str::<FrameRequest>(
            r#"{"datasetPath":"/tmp/a.ome.zarr","width":32,"height":24}"#
        )
        .is_err());
    }
    #[test]
    fn frame_controls_are_rejected_before_renderer_admission() {
        assert!(CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [10_000, -10_000],
            zoom: 0.25,
        }
        .validate()
        .is_ok());
        assert!(CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [10_001, 0],
            zoom: 1.0,
        }
        .validate()
        .is_err());
        assert!(CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: f32::NAN,
        }
        .validate()
        .is_err());
        assert!(CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 0.24,
        }
        .validate()
        .is_err());
    }

    #[test]
    fn frame_crosshair_is_all_or_nothing_and_orthogonal_only() {
        let request = |view, x, y, z| FrameRequest {
            focus_xyz: None,
            dataset: "cells3d".to_owned(),
            width: 32,
            height: 24,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
            orientation: None,
            request_id: 0,
            view_generation: 0,
            scene_revision: 0,
            view,
            render_intent: VolumeRenderIntent::Settled,
            depth: false,
            lossy_interactive: false,
            x,
            y,
            z,
            slice_axis: 2,
            slice_zooms: None,
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            instance_overlays: Vec::new(),
            movie_scene: None,
        };
        assert_eq!(
            request_crosshair(&request(RenderView::Orthogonal, Some(5), Some(6), Some(7))),
            Ok(Some([5, 6, 7]))
        );
        assert_eq!(
            request_crosshair(&request(RenderView::Orthogonal, None, None, None)),
            Ok(None)
        );
        assert!(
            request_crosshair(&request(RenderView::Orthogonal, Some(5), None, Some(7))).is_err()
        );
        assert!(
            request_crosshair(&request(RenderView::Volume, Some(5), Some(6), Some(7))).is_err()
        );
    }

    #[tokio::test]
    async fn newest_pending_request_replaces_only_its_own_session() {
        let (first_sender, first_receiver) = oneshot::channel();
        let (same_session_sender, _same_session_receiver) = oneshot::channel();
        let (other_session_sender, mut other_session_receiver) = oneshot::channel();
        let mut pending = PendingJobs::default();
        admit_pending(&mut pending, test_job(3, first_sender));
        admit_pending(&mut pending, test_job(4, other_session_sender));

        admit_pending(&mut pending, test_job(3, same_session_sender));

        assert!(matches!(
            first_receiver.await.unwrap(),
            Err(message) if message == SUPERSEDED_MESSAGE
        ));
        assert!(other_session_receiver.try_recv().is_err());
        assert_eq!(pending.order, VecDeque::from([SessionId(3), SessionId(4)]));
        assert_eq!(pending.take_next().unwrap().session_id, SessionId(3));
        assert_eq!(pending.take_next().unwrap().session_id, SessionId(4));
    }

    #[tokio::test]
    async fn pending_admission_uses_camera_generation_not_task_arrival_order() {
        let mut pending = PendingJobs::default();
        let (new_sender, _new_receiver) = oneshot::channel();
        let mut newer = test_job(7, new_sender);
        newer.request_generation = 20;
        admit_pending(&mut pending, newer);

        let (old_sender, old_receiver) = oneshot::channel();
        let mut older = test_job(7, old_sender);
        older.request_generation = 2;
        admit_pending(&mut pending, older);

        assert!(matches!(
            old_receiver.await.unwrap(),
            Err(message) if message == SUPERSEDED_MESSAGE
        ));
        assert_eq!(
            pending.take_next().unwrap().request_generation,
            20,
            "late scene preparation must not replace a newer camera"
        );
    }

    #[tokio::test]
    async fn closing_render_session_prunes_pending_work_explicitly() {
        let (sender, receiver) = oneshot::channel();
        let mut pending = PendingJobs::default();
        admit_pending(&mut pending, test_job(42, sender));
        let mut latest = HashMap::from([(SessionId(42), 17), (SessionId(7), 3)]);
        close_render_session(&mut latest, &mut pending, SessionId(42));
        assert_eq!(latest, HashMap::from([(SessionId(7), 3)]));
        assert!(pending.by_session.is_empty());
        assert!(pending.order.is_empty());
        assert!(matches!(
            receiver.await.unwrap(),
            Err(message) if message == SESSION_CLOSED_MESSAGE
        ));
    }

    #[tokio::test]
    async fn pending_interaction_outranks_settled_work_and_refinement_cannot_replace_it() {
        let mut pending = PendingJobs::default();
        let (settled_sender, _settled_receiver) = oneshot::channel();
        admit_pending(&mut pending, test_job(1, settled_sender));

        let (rejected_refine_sender, rejected_refine_receiver) = oneshot::channel();
        admit_pending(
            &mut pending,
            test_job_with_work(1, VolumeRenderWork::Refine, rejected_refine_sender),
        );
        assert!(matches!(
            rejected_refine_receiver.await.unwrap(),
            Err(message) if message == SUPERSEDED_MESSAGE
        ));

        let (refine_sender, _refine_receiver) = oneshot::channel();
        admit_pending(
            &mut pending,
            test_job_with_work(2, VolumeRenderWork::Refine, refine_sender),
        );
        let (interactive_sender, _interactive_receiver) = oneshot::channel();
        admit_pending(
            &mut pending,
            test_job_with_work(
                3,
                VolumeRenderWork::Present(VolumeRenderIntent::Interactive),
                interactive_sender,
            ),
        );

        assert_eq!(pending.take_next().unwrap().session_id, SessionId(3));
        assert_eq!(pending.take_next().unwrap().session_id, SessionId(1));
        assert_eq!(pending.take_next().unwrap().session_id, SessionId(2));
    }

    #[tokio::test]
    async fn pending_session_bound_rejects_a_new_session_without_evicting_another() {
        let mut pending = PendingJobs::default();
        for session_id in 0..MAX_PENDING_SESSIONS as u64 {
            let (sender, _receiver) = oneshot::channel();
            admit_pending(&mut pending, test_job(session_id, sender));
        }
        let (sender, receiver) = oneshot::channel();
        admit_pending(&mut pending, test_job(99, sender));

        assert!(matches!(
            receiver.await.unwrap(),
            Err(message) if message == PENDING_SESSION_LIMIT_MESSAGE
        ));
        assert_eq!(pending.by_session.len(), MAX_PENDING_SESSIONS);
        assert!(!pending.by_session.contains_key(&SessionId(99)));
    }

    #[test]
    fn xy_tile_windows_are_validated_before_rendering() {
        assert_eq!(
            parse_xy_tile_windows(Some("0:10:200,3:4.5:9")).unwrap(),
            vec![(0, [10.0, 200.0]), (3, [4.5, 9.0])]
        );
        assert!(parse_xy_tile_windows(Some("0:200:10")).is_err());
        assert!(parse_xy_tile_windows(Some("0:nan:10")).is_err());
        assert!(parse_xy_tile_windows(Some("0:1")).is_err());
    }

    #[test]
    fn profile_channels_are_nonempty_numeric_and_deduplicated() {
        assert_eq!(parse_profile_channels("3,1,3,0").unwrap(), vec![0, 1, 3]);
        assert!(parse_profile_channels("").is_err());
        assert!(parse_profile_channels("0,DAPI").is_err());
    }

    #[test]
    fn browser_dataset_names_are_stable_route_segments() {
        assert!(is_dataset_name("cells3d"));
        assert!(is_dataset_name("study_2026-09"));
        assert!(!is_dataset_name(""));
        assert!(!is_dataset_name("../cells"));
        assert!(!is_dataset_name("cells/other"));
        assert!(!is_dataset_name(&"a".repeat(65)));
    }

    #[test]
    fn frame_dataset_resolution_never_accepts_a_client_path() {
        let datasets = HashMap::from([(
            "cells3d".to_owned(),
            PathBuf::from("/private/cells3d.ome.zarr"),
        )]);
        assert_eq!(
            resolve_frame_dataset(&datasets, "cells3d").unwrap(),
            PathBuf::from("/private/cells3d.ome.zarr")
        );
        assert_eq!(
            resolve_frame_dataset(&datasets, "missing").unwrap_err().0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            resolve_frame_dataset(&datasets, "../cells3d")
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn zarr_asset_paths_reject_non_normal_components_before_file_access() {
        let root = Path::new("/tmp/newvolim-zarr-test-root");
        assert!(zarr_asset_path(root, "../secret").is_err());
        assert!(zarr_asset_path(root, "/etc/passwd").is_err());
        assert!(zarr_asset_path(root, "").is_err());
        assert!(zarr_asset_path(root, "c/0/0/0").is_err());
    }

    #[test]
    fn canonical_dataset_list_never_serializes_the_legacy_name_array() {
        let json = serde_json::to_value(DatasetList {
            records: Vec::new(),
            legacy_datasets: vec!["alpha".into(), "zeta".into()],
            sources: Vec::new(),
            entries: Vec::new(),
            metadata_keys: Vec::new(),
            plates: Vec::new(),
            catalog_revision: 0,
            scan: CatalogScanStatus::default(),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({"records": [], "sources": [], "entries": [], "metadataKeys": [], "plates": [], "catalogRevision": 0, "scan": {"catalogRevision":0,"running":false,"mode":"incremental","phase":"idle","startedAtMs":null,"completedAtMs":null,"elapsedMs":null,"datasets":0,"metadataReused":0,"metadataLoaded":0}})
        );
        assert!(!json.to_string().contains("private"));
    }

    #[test]
    fn catalog_entries_round_trip_when_empty_overlay_lists_are_omitted() {
        let entry = DatasetListEntry {
            dataset_id: newvolim_protocol::DatasetId("image".into()),
            name: "image".into(),
            source_id: "source".into(),
            path: vec!["image.ome.zarr".into()],
            absolute_path: Some("/allowed/image.ome.zarr".into()),
            overlay_of: None,
            overlays: Vec::new(),
            metadata: None,
        };
        let encoded = serde_json::to_string(&entry).unwrap();
        assert!(!encoded.contains("overlays"));
        let decoded: DatasetListEntry = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.overlays.is_empty());
        assert_eq!(decoded.name, entry.name);
    }

    #[test]
    fn dataset_listing_follows_the_scanned_disk_hierarchy() {
        let root = PathBuf::from("/data");
        let datasets = HashMap::from([
            ("alias".to_owned(), root.join("nested/sample.ome.zarr/0")),
            ("top".to_owned(), root.join("top.zarr")),
        ]);
        let sources = vec![CatalogSourceConfig {
            id: "data".into(),
            display_name: "Data".into(),
            root: Some(root),
            writable: true,
        }];
        let entries = dataset_list_entries(&datasets, &sources);
        assert_eq!(entries[0].name, "alias");
        assert_eq!(entries[0].source_id, "data");
        assert_eq!(entries[0].path, ["nested", "sample"]);
        assert_eq!(entries[1].name, "top");
        assert_eq!(entries[1].path, ["top"]);
    }

    #[test]
    fn catalog_directory_listing_includes_empty_folders_but_not_zarr_internals() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("project/empty")).unwrap();
        std::fs::create_dir_all(root.path().join("project/image.ome.zarr/0/internal")).unwrap();
        std::fs::create_dir_all(root.path().join("project/incomplete.ome.zarr/0/internal"))
            .unwrap();
        std::fs::create_dir_all(root.path().join("unrelated/raw/tree")).unwrap();
        std::fs::write(
            root.path().join("unrelated/raw/tree/image.tif"),
            b"not a zarr",
        )
        .unwrap();
        std::fs::write(
            root.path().join("project/image.ome.zarr/zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let directories = catalog_directories(root.path()).unwrap();
        assert!(directories.contains(&vec!["project".into()]));
        assert!(directories.contains(&vec!["project".into(), "empty".into()]));
        assert!(!directories
            .iter()
            .any(|path| path.iter().any(|part| part == "0")));
        assert!(!directories
            .iter()
            .any(|path| path.iter().any(|part| part.ends_with(".zarr"))));
        assert!(!directories.iter().any(|path| path[0] == "unrelated"));
        assert!(catalog_directory(
            root.path(),
            &["project".into(), "incomplete.ome.zarr".into(), "0".into()]
        )
        .is_err());
    }

    #[test]
    fn catalog_moves_never_replace_an_existing_destination() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.ome.zarr");
        let destination = root.path().join("destination/source.ome.zarr");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        assert!(move_catalog_paths(&[(source.clone(), destination.clone())]).is_err());
        assert!(source.is_dir());
        assert!(destination.is_dir());
        assert!(validate_catalog_components(&["..".into()]).is_err());
        assert!(validate_catalog_components(&["a/b".into()]).is_err());
    }

    #[test]
    fn dataset_listing_publishes_an_06_scene_once_but_keeps_native_sources_registered() {
        let root = tempfile::tempdir().unwrap();
        let container = root.path().join("ceh37.ome.zarr");
        let dic = container.join("DIC");
        let gfp = container.join("GFP");
        let derived = container.join("GFPmax");
        for path in [&dic, &gfp, &derived] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(
            container.join("zarr.json"),
            serde_json::to_vec(&serde_json::json!({
                "zarr_format": 3,
                "node_type": "group",
                "attributes": {"ome": {"version": "0.6", "scene": {
                    "coordinateSystems": [],
                    "coordinateTransformations": [
                        {"type": "identity", "input": {"path": "DIC"}, "output": {"name": "recording"}},
                        {"type": "identity", "input": {"path": "GFP"}, "output": {"name": "recording"}}
                    ]
                }}}
            }))
            .unwrap(),
        )
        .unwrap();
        let datasets = HashMap::from([
            ("ceh37-DIC".to_owned(), dic.clone()),
            ("ceh37-GFP".to_owned(), gfp.clone()),
            ("ceh37-GFPmax".to_owned(), derived.clone()),
        ]);
        let sources = vec![CatalogSourceConfig {
            id: "test".into(),
            display_name: "Test".into(),
            root: Some(root.path().to_owned()),
            writable: true,
        }];

        let entries = dataset_list_entries(&datasets, &sources);

        assert_eq!(datasets.len(), 3, "native image routes remain addressable");
        assert_eq!(entries.len(), 1, "the scene is one catalog image");
        assert_eq!(entries[0].name, "ceh37-DIC");
        assert_eq!(entries[0].path, ["ceh37"]);
        assert_eq!(entries[0].absolute_path.as_deref(), container.to_str());
    }

    #[test]
    fn dataset_listing_treats_an_older_ost_imageset_as_one_image() {
        let root = tempfile::tempdir().unwrap();
        let container = root.path().join("embryo.ome.zarr");
        let dic = container.join("DIC");
        let rfp = container.join("RFP");
        let projection = container.join("RFPmax");
        for path in [&dic, &rfp, &projection] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(
            container.join("zarr.json"),
            serde_json::to_vec(&serde_json::json!({
                "zarr_format": 3,
                "node_type": "group",
                "attributes": {
                    "ome": {"version": "0.5"},
                    "img2omezarr": {"ost": {"recording": "embryo", "images": [
                        {"path": "DIC", "derived": false},
                        {"path": "RFP", "derived": false},
                        {"path": "RFPmax", "derived": true}
                    ]}}
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let datasets = HashMap::from([
            ("embryo-DIC".to_owned(), dic),
            ("embryo-RFP".to_owned(), rfp),
            ("embryo-RFPmax".to_owned(), projection),
        ]);
        let sources = vec![CatalogSourceConfig {
            id: "test".into(),
            display_name: "Test".into(),
            root: Some(root.path().to_owned()),
            writable: true,
        }];

        let entries = dataset_list_entries(&datasets, &sources);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "embryo-DIC");
        assert_eq!(entries[0].path, ["embryo"]);
    }

    #[tokio::test]
    async fn the_access_gate_enforces_the_policy_readonly_accounts_and_audit() {
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, _) = test_services();
        let root = tempfile::tempdir().unwrap();
        let auth = AuthStore::open(&root.path().join("auth.sqlite3"), true, false, 1).unwrap();
        auth.add_user("viewer", "password1", true).unwrap();
        auth.add_user("editor", "password2", false).unwrap();
        let state = AppState {
            catalog: test_catalog(HashMap::new(), HashMap::new()),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth: auth.clone(),
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state, Vec::new(), None);
        let call = |method: &str, uri: &str, headers: Option<&HeaderMap>| {
            let mut request = Request::builder().method(method).uri(uri);
            if let Some(headers) = headers {
                for (name, value) in headers {
                    request = request.header(name, value);
                }
            }
            let body = if method == "GET" {
                Body::empty()
            } else {
                Body::from("{}")
            };
            app.clone().oneshot(
                request
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body)
                    .unwrap(),
            )
        };
        // Public operations need no session; others do.
        assert_eq!(
            call("GET", "/v1/auth/session", None)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            call("GET", "/v1/datasets", None).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        let viewer = auth_store_test_headers(&auth.login("viewer", "password1").unwrap().1);
        assert_eq!(
            call("GET", "/v1/datasets", Some(&viewer))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // Read-only: no jobs, no data changes; display state is fine to reach its handler.
        let refused = call("POST", "/v1/jobs", Some(&viewer)).await.unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(refused.into_body(), 4096)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("jobs.submit"));
        for (method, uri) in [
            ("POST", "/v1/jobs/x/retry"),
            ("POST", "/v1/datasets/rescan"),
            ("POST", "/v1/datasets/d/annotations"),
            ("PATCH", "/v1/datasets/d/objects/o/review"),
        ] {
            assert_eq!(
                call(method, uri, Some(&viewer)).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "{method} {uri}"
            );
        }
        assert_ne!(
            call("POST", "/v1/datasets/d/settings", Some(&viewer))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // A full account passes the gate, and the audited operation is logged before it runs.
        let editor = auth_store_test_headers(&auth.login("editor", "password2").unwrap().1);
        assert_ne!(
            call("POST", "/v1/datasets/rescan", Some(&editor))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let audited: i64 = rusqlite::Connection::open(root.path().join("auth.sqlite3"))
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE actor='editor' AND action='op:datasets.rescan'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(audited, 1);

        // The policy endpoint tells each account what it may do.
        let policy = call("GET", "/v1/auth/policy", Some(&viewer)).await.unwrap();
        let body = axum::body::to_bytes(policy.into_body(), 1 << 20)
            .await
            .unwrap();
        let policy: Vec<OperationPolicy> = serde_json::from_slice(&body).unwrap();
        let submit = policy.iter().find(|op| op.name == "jobs.submit").unwrap();
        assert!(!submit.allowed && submit.audited);
    }

    fn auth_store_test_headers(cookies: &[String]) -> HeaderMap {
        let pairs: Vec<&str> = cookies
            .iter()
            .map(|cookie| cookie.split(';').next().unwrap())
            .collect();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&pairs.join("; ")).unwrap(),
        );
        let csrf = pairs
            .iter()
            .find_map(|pair| pair.strip_prefix("rozt_csrf="))
            .unwrap();
        headers.insert(
            auth_store::CSRF_HEADER_NAME,
            HeaderValue::from_str(csrf).unwrap(),
        );
        headers
    }

    #[tokio::test]
    async fn segment_map_routes_split_redo_detach_and_list_fragments() {
        let dataset = feature_store::segment_map_split_fixture();
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("em".to_owned(), dataset.path().to_owned())]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state, Vec::new(), None);
        let call = |method: &'static str, uri: String, body: Option<serde_json::Value>| {
            let app = app.clone();
            async move {
                let mut request = Request::builder().method(method).uri(uri);
                if body.is_some() {
                    request = request.header(header::CONTENT_TYPE, "application/json");
                }
                let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
                let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (status, bytes)
            }
        };
        let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
        let base = "/v1/datasets/em/labels/frag";

        let (status, body) = call("GET", format!("{base}/segment-map/segments/10"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json(&body)["fragmentCount"], 5);

        let split = |expected: u64| {
            Some(serde_json::json!({
                "expectedRevision": expected, "segment": 10,
                "seedsA": [[0, 0, 0]], "seedsB": [4]
            }))
        };
        let (status, body) = call("POST", format!("{base}/segment-map/split"), split(0)).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let body = json(&body);
        assert_eq!(
            (body["segmentA"].as_u64(), body["segmentB"].as_u64()),
            (Some(10), Some(11))
        );
        assert_eq!(
            (body["fragmentsA"].as_u64(), body["fragmentsB"].as_u64()),
            (Some(2), Some(3))
        );
        assert_eq!(body["status"]["revision"], 1);
        assert_eq!(body["status"]["regionGraph"], true);
        let (status, _) = call("POST", format!("{base}/segment-map/split"), split(0)).await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, body) = call(
            "POST",
            format!("{base}/segment-map/undo"),
            Some(serde_json::json!({"expectedRevision": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json(&body)["status"]["canRedo"], true);
        let (status, _) = call(
            "POST",
            format!("{base}/segment-map/redo"),
            Some(serde_json::json!({"expectedRevision": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, body) = call(
            "POST",
            format!("{base}/segment-map/redo"),
            Some(serde_json::json!({"expectedRevision": 2})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(
            (body["edit"]["op"].as_str(), body["edit"]["redoes"].as_u64()),
            (Some("redo"), Some(2))
        );
        assert_eq!(body["status"]["canRedo"], false);

        let (status, body) = call("GET", format!("{base}/value?x=5&y=0"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json(&body)["id"], 11);

        // detach fragment 1 (voxel z=0, y=2, x=1) out of segment 10
        let (status, body) = call(
            "POST",
            format!("{base}/segment-map/detach"),
            Some(serde_json::json!({"expectedRevision": 3, "point": [0, 2, 1]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(json(&body)["edit"]["segments"], serde_json::json!([12]));
        let (status, body) = call("GET", format!("{base}/segment-map/segments/10"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json(&body)["fragments"], serde_json::json!([2]));
        let (status, _) = call(
            "POST",
            format!("{base}/segment-map/detach"),
            Some(serde_json::json!({"expectedRevision": 4, "fragment": 2})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "2 is alone in segment 10 now"
        );

        // show-fragments tiles
        let (status, body) = call(
            "GET",
            format!("{base}/tiles/xy/0/0/0/0?outline=true&fragments=true&segmentMapRevision=4"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert!(body.starts_with(b"\x89PNG"));
    }

    #[tokio::test]
    async fn segment_map_routes_merge_refuse_stale_revisions_and_undo() {
        let dataset = feature_store::segment_map_fixture(true);
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("em".to_owned(), dataset.path().to_owned())]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state, Vec::new(), None);
        let call = |method: &'static str, uri: String, body: Option<serde_json::Value>| {
            let app = app.clone();
            async move {
                let mut request = Request::builder().method(method).uri(uri);
                if body.is_some() {
                    request = request.header(header::CONTENT_TYPE, "application/json");
                }
                let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
                let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (status, bytes)
            }
        };
        let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
        let base = "/v1/datasets/em/labels/frag";

        let (status, body) = call("GET", format!("{base}/segment-map"), None).await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(
            (body["present"].as_bool(), body["revision"].as_u64()),
            (Some(true), Some(0))
        );

        let (status, body) = call("GET", format!("{base}/value?x=4&y=1"), None).await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(
            (body["id"].as_u64(), body["fragment"].as_u64()),
            (Some(10), Some(2))
        );

        let merge = |expected: u64| {
            Some(serde_json::json!({"expectedRevision": expected, "a": 20, "b": 30}))
        };
        let (status, body) = call("POST", format!("{base}/segment-map/merge"), merge(0)).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let body = json(&body);
        assert_eq!(body["status"]["revision"], 1);
        assert_eq!(body["edit"]["op"], "merge");
        assert_eq!(body["edit"]["segments"], serde_json::json!([20, 30]));

        let (status, _) = call("POST", format!("{base}/segment-map/merge"), merge(0)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(
            "POST",
            format!("{base}/segment-map/merge"),
            Some(serde_json::json!({"expectedRevision": 1, "a": 20, "b": 20})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // The tile route accepts the map revision as its cache identity.
        let (status, body) = call(
            "GET",
            format!("{base}/tiles/xy/0/0/0/0?outline=true&segmentMapRevision=1"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert!(body.starts_with(b"\x89PNG"));

        let (status, _) = call(
            "POST",
            format!("{base}/segment-map/undo"),
            Some(serde_json::json!({"expectedRevision": 0})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, body) = call(
            "POST",
            format!("{base}/segment-map/undo"),
            Some(serde_json::json!({"expectedRevision": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = json(&body);
        assert_eq!(
            (
                body["status"]["revision"].as_u64(),
                body["edit"]["undoes"].as_u64()
            ),
            (Some(2), Some(1))
        );
        assert_eq!(body["status"]["canUndo"], false);
    }

    #[tokio::test]
    async fn cors_allows_only_configured_origins_on_discovery_and_chunk_routes() {
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([(
                    "cells3d".to_owned(),
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../../test-data/cells3d-anisotropic.ome.zarr")
                        .canonicalize()
                        .unwrap(),
                )]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(
            state,
            vec![HeaderValue::from_static("https://viewer.example")],
            None,
        );
        let allowed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/datasets")
                    .header(header::ORIGIN, "https://viewer.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        assert_eq!(
            allowed.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&HeaderValue::from_static("https://viewer.example"))
        );

        let chunk = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/datasets/cells3d/zarr/zarr.json")
                    .header(header::ORIGIN, "https://viewer.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(chunk.status(), StatusCode::OK);
        assert_eq!(
            chunk.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&HeaderValue::from_static("https://viewer.example"))
        );
        assert_eq!(
            chunk.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );

        let denied = app
            .oneshot(
                Request::builder()
                    .uri("/v1/datasets")
                    .header(header::ORIGIN, "https://untrusted.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::OK);
        assert!(denied
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }

    #[tokio::test]
    async fn loopback_routes_expose_only_named_dataset_metadata_and_normal_assets() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr")
            .canonicalize()
            .unwrap();
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let app = app_router(
            AppState {
                catalog: test_catalog(
                    HashMap::from([("cells3d".to_owned(), root)]),
                    HashMap::new(),
                ),
                catalog_scan: CatalogScanCoordinator::default(),
                registry_config: RegistryConfig::default(),
                render_queue,
                next_session_id: Arc::new(AtomicU64::new(1)),
                sessions: SessionStore::default(),
                annotations: AnnotationStore::default(),
                features: FeatureStore::default(),
                uploads: test_uploads(),
                jobs,
                auth,
                model_catalog: ModelCatalog::default(),
                sam: None,
                sam_masks: SamMaskStore::default(),
                annotation_snapshots: AnnotationSnapshotStore::default(),
                movies: MovieStore::default(),
                views: ViewStore::default(),
            },
            vec![],
            None,
        );

        let discovery = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/datasets")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(discovery.status(), StatusCode::OK);
        let discovery = to_bytes(discovery.into_body(), 4 * 1024).await.unwrap();
        assert_eq!(discovery.as_ref(), br#"{"datasets":["cells3d"]}"#);

        let metadata = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/datasets/cells3d/zarr/zarr.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(metadata.status(), StatusCode::OK);
        assert_eq!(
            metadata.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/json"))
        );
        let metadata = to_bytes(metadata.into_body(), MAX_ZARR_ASSET_BYTES as usize)
            .await
            .unwrap();
        assert!(std::str::from_utf8(&metadata)
            .unwrap()
            .contains("multiscales"));

        for route in [
            "/v1/datasets/missing/zarr/zarr.json",
            "/v1/datasets/cells3d/zarr/../Cargo.toml",
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(route).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_ne!(
                response.status(),
                StatusCode::OK,
                "unsafe route {route} was served"
            );
        }
    }

    /// With `--page-dir` the built page is served from the API's own origin: `/` is the
    /// directory's `index.html`, its assets resolve beside it, API routes still win, unknown
    /// paths are 404, and without the option `/` is 404 as before.
    #[tokio::test]
    async fn page_dir_serves_the_built_page_beside_the_api() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr")
            .canonicalize()
            .unwrap();
        let page = tempfile::tempdir().unwrap();
        std::fs::write(
            page.path().join("index.html"),
            "<title>newvolim page</title>",
        )
        .unwrap();
        std::fs::write(page.path().join("app.js"), "window.newvolim = 1;").unwrap();
        let state = || {
            let (render_queue, _receiver) = mpsc::channel(1);
            let (jobs, auth) = test_services();
            AppState {
                catalog: test_catalog(
                    HashMap::from([("cells3d".to_owned(), root.clone())]),
                    HashMap::new(),
                ),
                catalog_scan: CatalogScanCoordinator::default(),
                registry_config: RegistryConfig::default(),
                render_queue,
                next_session_id: Arc::new(AtomicU64::new(1)),
                sessions: SessionStore::default(),
                annotations: AnnotationStore::default(),
                features: FeatureStore::default(),
                uploads: test_uploads(),
                jobs,
                auth,
                model_catalog: ModelCatalog::default(),
                sam: None,
                sam_masks: SamMaskStore::default(),
                annotation_snapshots: AnnotationSnapshotStore::default(),
                movies: MovieStore::default(),
                views: ViewStore::default(),
            }
        };
        let get = |app: Router, uri: &str| {
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let content_type = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .map(|value| value.to_str().unwrap().to_owned());
                let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                    .await
                    .unwrap();
                (
                    status,
                    content_type,
                    String::from_utf8_lossy(&body).into_owned(),
                )
            }
        };

        let app = app_router(state(), vec![], Some(page.path().to_path_buf()));
        let (status, content_type, body) = get(app.clone(), "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content_type.as_deref(), Some("text/html"));
        assert_eq!(body, "<title>newvolim page</title>");
        let (status, content_type, body) = get(app.clone(), "/app.js").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            content_type
                .as_deref()
                .unwrap()
                .starts_with("text/javascript"),
            "{content_type:?}"
        );
        assert_eq!(body, "window.newvolim = 1;");
        let (status, _, body) = get(app.clone(), "/v1/datasets").await;
        assert_eq!(
            status,
            StatusCode::OK,
            "API routes take precedence over files"
        );
        assert!(body.contains("cells3d"));
        let (status, _, _) = get(app.clone(), "/missing.js").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = get(app, "/../Cargo.toml").await;
        assert_ne!(status, StatusCode::OK, "no path escapes the page directory");

        let bare = app_router(state(), vec![], None);
        let (status, _, _) = get(bare, "/").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "no page without --page-dir");
    }

    /// The settings route reads and writes the session's depth scale, refuses a scale outside
    /// the session's bounds without changing it, and the scale then reaches the browser plan.
    #[tokio::test]
    async fn settings_route_sets_the_depth_scale_the_plan_renders_with() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr")
            .canonicalize()
            .unwrap();
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("cells3d".to_owned(), root)]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state, vec![], None);
        let call = |app: Router, method: &str, uri: &str, body: Option<String>| {
            let mut request = Request::builder().method(method).uri(uri);
            if body.is_some() {
                request = request.header(header::CONTENT_TYPE, "application/json");
            }
            let request = request
                .body(body.map(Body::from).unwrap_or_else(Body::empty))
                .unwrap();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 1 << 24)
                    .await
                    .unwrap();
                (status, String::from_utf8_lossy(&bytes).into_owned())
            }
        };
        let (status, body) = call(app.clone(), "GET", "/v1/datasets/cells3d/settings", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"depthScale": 1.0, "timepoint": 0, "timepointCount": 1})
        );
        let (status, plan_body) = call(
            app.clone(),
            "GET",
            "/v1/datasets/cells3d/portable/plan?width=32&height=24",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let plan_at_one: serde_json::Value = serde_json::from_str(&plan_body).unwrap();
        assert_eq!(
            plan_at_one["camera"]["forwardZyx"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert!(
            plan_body.len() < 20_000,
            "the plan should carry a fitted camera, not 768 pixel rays"
        );
        let (status, oriented_body) = call(
            app.clone(), "GET",
            "/v1/datasets/cells3d/portable/plan?width=32&height=24&orientation=0,-0.47942555,0,0.87758255",
            None,
        ).await;
        assert_eq!(status, StatusCode::OK, "{oriented_body}");
        let oriented: serde_json::Value = serde_json::from_str(&oriented_body).unwrap();
        assert_ne!(
            oriented["camera"]["originZyx"],
            plan_at_one["camera"]["originZyx"]
        );
        let (status, focused_body) = call(
            app.clone(),
            "GET",
            "/v1/datasets/cells3d/portable/plan?width=32&height=24&focusXyz=0.25,0.5,0.75",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{focused_body}");
        let focused: serde_json::Value = serde_json::from_str(&focused_body).unwrap();
        assert_ne!(
            focused["camera"]["originZyx"],
            plan_at_one["camera"]["originZyx"]
        );
        let (status, body) = call(
            app.clone(),
            "POST",
            "/v1/datasets/cells3d/settings",
            Some(r#"{"depthScale": 2.5}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"depthScale": 2.5, "timepoint": 0, "timepointCount": 1})
        );
        let (status, body) = call(
            app.clone(),
            "POST",
            "/v1/datasets/cells3d/settings",
            Some(r#"{"depthScale": 0}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (_, body) = call(app.clone(), "GET", "/v1/datasets/cells3d/settings", None).await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["depthScale"],
            2.5,
            "a refused write leaves the old scale"
        );
        let plan_at_two_and_a_half: serde_json::Value = serde_json::from_str(
            &call(
                app.clone(),
                "GET",
                "/v1/datasets/cells3d/portable/plan?width=32&height=24",
                None,
            )
            .await
            .1,
        )
        .unwrap();
        let ratio = plan_at_two_and_a_half["opacityReference"].as_f64().unwrap()
            / plan_at_one["opacityReference"].as_f64().unwrap();
        assert!(
            (ratio - 2.5).abs() < 1e-4,
            "the plan's opacity reference scales: {ratio}"
        );
        let (status, body) = call(
            app.clone(),
            "POST",
            "/v1/datasets/cells3d/settings",
            Some(r#"{"depthScale":100}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let plan_at_hundred: serde_json::Value = serde_json::from_str(
            &call(
                app.clone(),
                "GET",
                "/v1/datasets/cells3d/portable/plan?width=32&height=24",
                None,
            )
            .await
            .1,
        )
        .unwrap();
        let ratio = plan_at_hundred["opacityReference"].as_f64().unwrap()
            / plan_at_one["opacityReference"].as_f64().unwrap();
        assert!(
            (ratio - 100.0).abs() < 1e-3,
            "the plan reaches the slider maximum: {ratio}"
        );
        let (status, _) = call(
            app,
            "POST",
            "/v1/datasets/cells3d/settings",
            Some(r#"{"depthScale":100.01}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn trace_graph_overlay_saves_without_modifying_source() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.ome.zarr");
        let overlay = temp.path().join("review.ome.zarr");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&overlay).unwrap();
        // Self-contained metadata fixture: revision binding must not depend on optional test downloads.
        std::fs::write(source.join("zarr.json"),r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[7,3,2]}]}]}]}}}"#).unwrap();
        std::fs::create_dir_all(source.join("0")).unwrap();
        std::fs::write(source.join("0/zarr.json"),r#"{"zarr_format":3,"node_type":"array","shape":[8,32,32],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[8,32,32]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}}"#).unwrap();
        std::fs::write(overlay.join("zarr.json"),serde_json::to_vec(&serde_json::json!({"zarr_format":3,"node_type":"group","attributes":{"overlay":{"version":1,"source":source}}})).unwrap()).unwrap();
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("review".into(), source.clone())]),
                HashMap::from([("review".into(), overlay.clone())]),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        assert_eq!(annotation_dataset(&state, "review").unwrap(), overlay);
        // No prior image request: the layer must bind the image revision rather than the overlay's metadata.
        let layer = create_annotation_layer(
            State(state.clone()),
            AxumPath("review".into()),
            Json(AnnotationLayerCreateRequest {
                name: "network".into(),
                kind: newvolim_protocol::AnnotationLayerKind::Annotation,
                coordinate_system: None,
            }),
        )
        .await
        .unwrap()
        .0;
        let revision = state.sessions.revision_for("review", &source).unwrap();
        assert_eq!(layer.source_revision, revision);
        let semantic=serde_json::from_value(serde_json::json!({"kind":"graph","data":{
            "graphId":"trace","coordinateSystem":{"id":"native","datasetId":"review","sourceRevision":revision,"axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":[{"id":"0","position":[1.,2.,3.]},{"id":"1","position":[4.,5.,6.]}],"edges":[{"id":"edge","source":"0","target":"1"}]
        }})).unwrap();
        let item = QuPathAnnotation {
            semantic: Some(semantic),
            locked: true,
            ..Default::default()
        };
        let _ = add_annotation(
            State(state.clone()),
            AxumPath(("review".into(), layer.id)),
            Json(item),
        )
        .await
        .unwrap();
        let saved = save_annotation_layer(State(state), AxumPath(("review".into(), layer.id)))
            .await
            .unwrap()
            .0;
        assert!(Path::new(&saved).starts_with(&overlay));
        assert!(overlay
            .join("annotations/network/annotations.geojson")
            .is_file());
        assert!(!source.join("annotations").exists());
        assert!(revision.ends_with(&zarr_metadata_revision(&source).unwrap()));
    }

    #[tokio::test]
    async fn annotation_routes_edit_geojson_and_project_into_the_3d_camera() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr")
            .canonicalize()
            .unwrap();
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(HashMap::from([("cells3d".into(), root)]), HashMap::new()),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state, vec![], None);
        let call = |app: Router, method: &str, uri: String, body: Option<String>| {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.map(Body::from).unwrap_or_else(Body::empty))
                .unwrap();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
                (status, bytes)
            }
        };
        let prefix = "/v1/datasets/cells3d/annotations";
        let (status, layer) = call(
            app.clone(),
            "POST",
            prefix.into(),
            Some(r#"{"name":"test"}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let layer: AnnotationLayer = serde_json::from_slice(&layer).unwrap();
        let uri = format!("{prefix}/{}", layer.id);
        let mut point = QuPathAnnotation::point(8.0, 8.0, newvolim_scene::qupath::Plane::at(1, 0));
        point.z_extent = 2;
        let (status, stored) = call(
            app.clone(),
            "POST",
            uri.clone(),
            Some(serde_json::to_string(&point).unwrap()),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&stored)
        );
        let stored: QuPathAnnotation = serde_json::from_slice(&stored).unwrap();
        assert_eq!(stored.id, 1);
        let (status, exported) = call(app.clone(), "GET", format!("{uri}/geojson"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(qupath_geojson::parse(&exported).unwrap().len(), 1);
        let (status, projection) = call(
            app.clone(),
            "GET",
            format!("{prefix}/projection?width=64&height=48"),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&projection)
        );
        let words: Vec<u32> = serde_json::from_slice(&projection).unwrap();
        assert!(!words.is_empty());
        assert_eq!(words.len() % 13, 0);
        assert!(
            words.len() >= 39,
            "a Z span projects its start, end and connector"
        );
        let (status, hidden) = call(
            app.clone(),
            "PUT",
            format!("{uri}/visibility"),
            Some(r#"{"visible":false}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !serde_json::from_slice::<AnnotationLayer>(&hidden)
                .unwrap()
                .visible
        );
        let (status, projection) = call(
            app.clone(),
            "GET",
            format!("{prefix}/projection?width=64&height=48"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(serde_json::from_slice::<Vec<u32>>(&projection)
            .unwrap()
            .is_empty());
        let (status, _) = call(
            app.clone(),
            "PUT",
            format!("{uri}/visibility"),
            Some(r#"{"visible":true}"#.into()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(app.clone(), "DELETE", format!("{uri}/{}", stored.id), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, projection) = call(
            app.clone(),
            "GET",
            format!("{prefix}/projection?width=64&height=48"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(serde_json::from_slice::<Vec<u32>>(&projection)
            .unwrap()
            .is_empty());
        let (status, _) = call(app.clone(), "DELETE", uri.clone(), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, layers) = call(app, "GET", prefix.into(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(serde_json::from_slice::<Vec<AnnotationLayer>>(&layers)
            .unwrap()
            .is_empty());
    }

    /// A socket frame request carries the ray-distance PFM only when it asks (`depth: true`);
    /// the page never asks, which saves 888 KB of base64 per pane-sized frame.
    #[test]
    fn socket_frame_requests_ask_for_depth_explicitly() {
        let plain = serde_json::from_str::<SocketRequest>(
            r#"{"dataset":"d","width":2,"height":1,"requestId":1,"view":"volume"}"#,
        )
        .unwrap();
        let SocketRequest::Frame(plain) = plain else {
            panic!("a frame request")
        };
        assert!(!plain.depth);
        let with = serde_json::from_str::<SocketRequest>(
            r#"{"dataset":"d","width":2,"height":1,"requestId":1,"view":"volume","depth":true}"#,
        )
        .unwrap();
        let SocketRequest::Frame(with) = with else {
            panic!("a frame request")
        };
        assert!(with.depth);
        // The socket branch drops the PFM unless asked: pinned by reading the branch itself.
        let source = include_str!("main.rs");
        let branch = &source[source.find("let wants_depth = request.depth;").unwrap()..];
        assert!(branch[..600].contains("rendered.ray_distance_pfm = None;"));
    }

    #[tokio::test]
    async fn named_local_frame_route_renders_a_real_palace_png_without_a_tcp_listener() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr")
            .canonicalize()
            .unwrap();
        let (render_queue, queue_receiver) = mpsc::channel(1);
        tokio::spawn(render_dispatcher(
            queue_receiver,
            PalaceNativeConfig::default(),
        ));
        let (jobs, auth) = test_services();
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("cells3d".to_owned(), root)]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state.clone(), vec![], None);

        let invalid_controls = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/frame")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"dataset":"cells3d","width":32,"height":24,"zoom":0.24}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid_controls.status(), StatusCode::BAD_REQUEST);

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/frame")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"dataset":"cells3d","width":32,"height":24,"orbitX":24,"orbitY":-12,"zoom":1.1}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("image/png"))
        );
        let timing = response
            .headers()
            .get(header::HeaderName::from_static("server-timing"))
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            timing
                .strip_prefix("render;dur=")
                .and_then(|value| value.split(',').next())
                .and_then(|value| value.trim().parse::<f64>().ok())
                .is_some_and(|value| value.is_finite() && value >= 0.0),
            "frame route returned an invalid Server-Timing value: {timing:?}"
        );
        // The second metric names the route; on a host with a WGPU adapter that is the portable
        // demand route, otherwise Palace's Vulkan raycaster.
        assert!(
            [
                "portable-demand",
                "portable-palace",
                "portable-native",
                "vulkan"
            ]
            .iter()
            .any(|route| timing.contains(&format!("route;desc=\"{route}\""))),
            "frame route did not name its renderer: {timing:?}"
        );
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert!(body.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(png_dimensions(&body), [32, 24]);

        let default_view = enqueue_render(
            &state,
            SessionId(1),
            FrameRequest {
                focus_xyz: None,
                dataset: "cells3d".to_owned(),
                width: 32,
                height: 24,
                orbit_x: 0,
                orbit_y: 0,
                zoom: 1.0,
                orientation: None,
                request_id: 1,
                view_generation: 0,
                scene_revision: 0,
                view: RenderView::Volume,
                render_intent: VolumeRenderIntent::Settled,
                depth: false,
                lossy_interactive: false,
                x: None,
                y: None,
                z: None,
                slice_axis: 2,
                slice_zooms: None,
                object_overlays: Vec::new(),
                selected_label_overlays: Vec::new(),
                instance_overlays: Vec::new(),
                movie_scene: None,
            },
        )
        .await
        .unwrap();
        let RenderOutput::Volume(default_view) = default_view else {
            panic!("default volume request returned orthogonal panes")
        };
        assert!(default_view.png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(png_dimensions(&default_view.png), [32, 24]);
        assert_ne!(
            default_view.png,
            body.as_ref(),
            "non-default orbit/zoom must alter the rendered Palace frame"
        );

        let orthogonal = enqueue_render(
            &state,
            SessionId(2),
            FrameRequest {
                focus_xyz: None,
                dataset: "cells3d".to_owned(),
                width: 32,
                height: 24,
                orbit_x: 0,
                orbit_y: 0,
                zoom: 1.0,
                orientation: None,
                request_id: 2,
                view_generation: 0,
                scene_revision: 0,
                view: RenderView::Orthogonal,
                render_intent: VolumeRenderIntent::Settled,
                depth: false,
                lossy_interactive: false,
                // Deliberately outside the fixture extent: the shared renderer boundary must
                // clamp all three linked panes before it reaches Palace.
                x: Some(u32::MAX),
                y: Some(u32::MAX),
                z: Some(u32::MAX),
                slice_axis: 2,
                slice_zooms: None,
                object_overlays: Vec::new(),
                selected_label_overlays: Vec::new(),
                instance_overlays: Vec::new(),
                movie_scene: None,
            },
        )
        .await
        .unwrap();
        let RenderOutput::Orthogonal(orthogonal) = orthogonal else {
            panic!("orthogonal request returned a volume frame")
        };
        assert_eq!(orthogonal.voxel_shape_xyz, [128, 128, 32]);
        assert_eq!(orthogonal.crosshair_xyz, [127, 127, 31]);
        assert!(orthogonal.render_ms.is_finite() && orthogonal.render_ms >= 0.0);
        assert!(orthogonal
            .png
            .iter()
            .all(|png| png.starts_with(b"\x89PNG\r\n\x1a\n")));
        // Interactive orthogonal responses are pane-sized viewports for every plane. Their
        // capture metadata registers them back into voxel space while the next viewport loads.
        assert!(orthogonal.viewport);
        assert_eq!(png_dimensions(&orthogonal.png[0]), [32, 24], "XY");
        assert_eq!(png_dimensions(&orthogonal.png[1]), [32, 24], "XZ");
        assert_eq!(png_dimensions(&orthogonal.png[2]), [32, 24], "YZ");
    }
    #[tokio::test]
    async fn physical_surface_http_import_coexists_with_roi_refresh_and_persists() {
        let data = tempfile::tempdir().unwrap();
        physical_object_store::test_fixture(data.path());
        let root = data.path().canonicalize().unwrap();
        let persistence = tempfile::tempdir().unwrap();
        let (render_queue, _receiver) = mpsc::channel(1);
        let (jobs, auth) = test_services();
        let sessions =
            SessionStore::default().with_physical_state(Some(persistence.path().to_owned()));
        let state = AppState {
            catalog: test_catalog(
                HashMap::from([("surface".into(), root.clone())]),
                HashMap::new(),
            ),
            catalog_scan: CatalogScanCoordinator::default(),
            registry_config: RegistryConfig::default(),
            render_queue,
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: sessions.clone(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
        };
        let app = app_router(state, vec![], None);
        let call = |app: Router, method: &str, uri: String, body: Option<serde_json::Value>| {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .body(
                    body.map(|v| Body::from(v.to_string()))
                        .unwrap_or_else(Body::empty),
                )
                .unwrap();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
                (status, bytes)
            }
        };
        let prefix = "/v1/datasets/surface/physical-objects";
        let document = serde_json::json!({"formatVersion":2,"datasetRoot":root.display().to_string(),"coordinateUnits":"micrometer","annotations":[{"id":0,"label":"fit","geometry":{"TriangleMesh":{"vertices":[[10.,20.,30.],[11.5,20.,30.],[10.,26.,40.]],"triangles":[[0,1,2]],"wireframe":true}},"color_srgb":[0,255,255],"visible":true}]});
        let (status, body) = call(app.clone(), "POST", prefix.into(), Some(document.clone())).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let saved: physical_object_store::Document = serde_json::from_slice(&body).unwrap();
        let id = saved.annotations[0].id.0;
        assert_eq!(id, physical_object_store::ID_BASE);
        let (status, body) = call(
            app.clone(),
            "POST",
            "/v1/datasets/surface/annotations".into(),
            Some(serde_json::json!({"name":"keep"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let roi: AnnotationLayer = serde_json::from_slice(&body).unwrap();
        let point = QuPathAnnotation::point(1., 1., newvolim_scene::qupath::Plane::at(1, 0));
        let (status, _) = call(
            app.clone(),
            "POST",
            format!("/v1/datasets/surface/annotations/{}", roi.id),
            Some(serde_json::to_value(point).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(
            app.clone(),
            "GET",
            "/v1/datasets/surface/annotations/projection?width=64&height=48".into(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let words: Vec<u32> = serde_json::from_slice(&body).unwrap();
        assert!(
            words.contains(&(id as u32 + 1)),
            "surface ID must survive QuPath refresh and project"
        );
        let (status, _) = call(
            app.clone(),
            "PATCH",
            format!("{prefix}/{id}"),
            Some(serde_json::json!({"visible":false,"wireframe":false,"label":"Renamed fit","color_srgb":[12,34,56],"opacity":0.4,"color_override_srgb":[70,80,90]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = sessions.session_for("surface", &root).unwrap();
        let store = physical_object_store::PhysicalObjectStore::with_root(Some(
            persistence.path().to_owned(),
        ));
        let reloaded = store.list(&root, &snapshot).unwrap();
        assert!(!reloaded.annotations[0].visible);
        assert_eq!(reloaded.annotations[0].label, "Renamed fit");
        assert_eq!(reloaded.annotations[0].color_srgb, [12, 34, 56]);
        assert_eq!(reloaded.annotations[0].opacity, 0.4);
        assert_eq!(
            reloaded.annotations[0].color_override_srgb,
            Some([70, 80, 90])
        );
        let (status, body) = call(app.clone(), "DELETE", format!("{prefix}/{id}"), None).await;
        assert_eq!(status, StatusCode::OK);
        let remaining: physical_object_store::Document = serde_json::from_slice(&body).unwrap();
        assert!(remaining.annotations.is_empty());
        let mut invalid = document;
        invalid["coordinateUnits"] = serde_json::json!("nanometer");
        let (status, _) = call(app.clone(), "POST", prefix.into(), Some(invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = call(app.clone(), "DELETE", prefix.into(), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) =
            call(app, "GET", "/v1/datasets/surface/annotations".into(), None).await;
        assert_eq!(status, StatusCode::OK);
        let rois: Vec<AnnotationLayer> = serde_json::from_slice(&body).unwrap();
        assert_eq!(rois[0].annotations.len(), 1);
    }
    #[test]
    fn physical_surface_unitless_and_mixed_unit_images_remain_viewable() {
        for mode in ["unitless", "mixed"] {
            let data = tempfile::tempdir().unwrap();
            physical_object_store::test_fixture(data.path());
            let path = data.path().join(".zattrs");
            let mut metadata: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let axes = metadata["multiscales"][0]["axes"].as_array_mut().unwrap();
            if mode == "unitless" {
                for axis in axes {
                    axis.as_object_mut().unwrap().remove("unit");
                }
            } else {
                axes[0]["unit"] = serde_json::json!("nanometer");
            }
            std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
            let session = SessionStore::default()
                .session_for("image", data.path())
                .unwrap();
            assert_eq!(session.layer_channels().len(), 1);
            assert!(!physical_object_store::PhysicalObjectStore::supports_units(
                &session
            ));
            assert!(physical_object_store::PhysicalObjectStore::default()
                .list(data.path(), &session)
                .is_err());
        }
    }
}
