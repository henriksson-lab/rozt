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

mod checkpoint_digest_cache;
use checkpoint_digest_cache::CheckpointDigestCache;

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

mod catalog_identity_index;
use catalog_identity_index::CatalogIdentityIndex;

#[derive(Clone, Debug)]
struct CatalogSourceConfig {
    id: String,
    display_name: String,
    root: Option<PathBuf>,
    writable: bool,
}

mod catalog_scan_coordinator;
use catalog_scan_coordinator::CatalogScanCoordinator;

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

mod session_store;
use session_store::SessionStore;

// A tab gets its own mutable recipe. Native readers/chunk caches remain shared.
tokio::task_local! { static REQUEST_VIEW_SCOPE: Option<String>; }
fn current_view_scope() -> Option<String> {
    REQUEST_VIEW_SCOPE.try_with(Clone::clone).ok().flatten()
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

mod dataset_api;
use dataset_api::add_annotation;
use dataset_api::add_dataset_layer;
#[cfg(test)]
use dataset_api::annotation_dataset;
use dataset_api::annotation_layer;
use dataset_api::annotation_layers;
use dataset_api::annotation_projection;
use dataset_api::annotation_roi_tables;
use dataset_api::apply_channel_edit;
use dataset_api::apply_layer_visibility;
use dataset_api::bind_instance_annotations;
use dataset_api::browser_scene;
use dataset_api::browser_scene_chunks;
#[cfg(test)]
use dataset_api::browser_scene_packet;
use dataset_api::browser_scene_plan;
use dataset_api::browser_scene_rays;
use dataset_api::browser_source_chunks;
use dataset_api::browser_source_plan;
use dataset_api::catalog_metadata;
use dataset_api::clear_physical_objects;
use dataset_api::create_annotation_layer;
use dataset_api::dataset_channels;
use dataset_api::dataset_image_descriptor;
use dataset_api::dataset_image_group;
use dataset_api::dataset_image_metadata;
use dataset_api::dataset_instance_overlays;
use dataset_api::dataset_object_markers;
use dataset_api::dataset_settings;
use dataset_api::delete_annotation;
use dataset_api::delete_annotation_layer;
use dataset_api::detach_annotation;
use dataset_api::edit_physical_object;
use dataset_api::export_annotation_geojson;
use dataset_api::health;
use dataset_api::import_annotation_geojson;
use dataset_api::import_annotation_roi;
use dataset_api::import_physical_objects;
use dataset_api::instance_annotation_layers;
use dataset_api::instance_annotation_owners;
use dataset_api::landmark_surface_pick;
use dataset_api::metadata_key_summaries;
use dataset_api::move_dataset_layer;
#[cfg(test)]
use dataset_api::parse_focus_query;
#[cfg(test)]
use dataset_api::parse_orientation_query;
use dataset_api::patch_dataset_metadata;
use dataset_api::physical_objects;
use dataset_api::placed_instance_overlays;
use dataset_api::protocol_metadata_document;
use dataset_api::remove_dataset_layer;
use dataset_api::remove_physical_object;
use dataset_api::renest_annotation_layer;
use dataset_api::replace_annotation_state;
use dataset_api::replace_dataset_image_metadata;
use dataset_api::resolved_image_group;
use dataset_api::restore_image_comparison;
use dataset_api::save_annotation_layer;
use dataset_api::save_annotation_roi;
use dataset_api::save_annotation_to;
use dataset_api::scene_settings;
use dataset_api::set_annotation_visibility;
use dataset_api::set_dataset_channel;
use dataset_api::set_dataset_image_display_state;
use dataset_api::set_dataset_layer_placement;
use dataset_api::set_dataset_layer_transform;
use dataset_api::set_dataset_layer_visibility;
use dataset_api::set_dataset_settings;
use dataset_api::update_annotation;
use dataset_api::validated_image_placement;

#[derive(Deserialize)]
struct AnnotationVisibility {
    visible: bool,
}

#[derive(Deserialize)]
struct AnnotationSaveTarget {
    target: String,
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

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceAnnotationQuery {
    recipe: Option<String>,
    annotation_visibility: Option<String>,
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

mod view_routes;
use view_routes::auth_gate;
use view_routes::auth_guest_login;
use view_routes::auth_login;
use view_routes::auth_logout;
use view_routes::auth_policy;
use view_routes::auth_session;
use view_routes::create_annotation_snapshot;
use view_routes::create_bookmark;
use view_routes::create_movie;
use view_routes::delete_bookmark;
use view_routes::delete_movie;
use view_routes::get_annotation_snapshot;
use view_routes::get_bookmark;
use view_routes::get_model_preview_artifact;
use view_routes::get_movie;
use view_routes::get_shared_view;
use view_routes::list_annotation_snapshots;
use view_routes::list_bookmarks;
use view_routes::list_models;
use view_routes::list_movies;
use view_routes::list_shared_views;
use view_routes::movie_keyframe_thumbnail;
use view_routes::object_table_revision;
use view_routes::revoke_shared_view;
use view_routes::set_model_alias;
use view_routes::set_model_archived;
use view_routes::share_bookmark;
use view_routes::share_current_view;
use view_routes::update_bookmark;
use view_routes::update_movie;
use view_routes::zarr_metadata_revision;

mod job_routes;
use job_routes::append_upload;
use job_routes::approve_job_review;
use job_routes::cancel_job;
use job_routes::cancel_job_batch;
use job_routes::clear_completed_jobs;
use job_routes::clear_job;
use job_routes::compatible_job_definitions;
use job_routes::complete_upload;
use job_routes::create_job_launch_draft;
use job_routes::create_upload;
use job_routes::delete_job_launch_draft;
use job_routes::delete_upload;
use job_routes::get_job_launch_draft;
use job_routes::get_upload;
use job_routes::job_artifact;
use job_routes::job_batch_summary;
use job_routes::job_definition_compatibility;
use job_routes::job_definitions;
use job_routes::job_definitions_v2;
use job_routes::job_detail;
use job_routes::job_events;
use job_routes::job_label_preview;
use job_routes::job_label_preview_plane_tile;
use job_routes::job_label_preview_tile;
use job_routes::job_notifications;
use job_routes::job_output_roots;
use job_routes::job_progress;
use job_routes::job_projection;
use job_routes::job_projection_notifications;
use job_routes::job_stderr;
use job_routes::job_stdout;
use job_routes::list_jobs;
use job_routes::patch_job_launch_draft;
use job_routes::pause_job;
use job_routes::reject_job_review;
use job_routes::resume_job;
use job_routes::retry_job;
use job_routes::retry_job_cleanup;
use job_routes::submit_job;
use job_routes::submit_job_batch;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JobDefinitionV2 {
    #[serde(flatten)]
    summary: newvolim_protocol::JobDefinitionSummary,
    input_contract: JobInputContract,
    output_contract: JobOutputContract,
}

#[derive(Deserialize)]
struct UploadOffsetQuery {
    offset: u64,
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

mod catalog_routes;
#[cfg(test)]
use catalog_routes::catalog_directories;
#[cfg(test)]
use catalog_routes::catalog_directory;
use catalog_routes::catalog_scan_status;
use catalog_routes::create_catalog_directory;
#[cfg(test)]
use catalog_routes::dataset_publication_changed;
use catalog_routes::get_plate;
use catalog_routes::invalidate_dataset;
use catalog_routes::list_catalog_directories;
use catalog_routes::list_datasets;
use catalog_routes::list_plates;
use catalog_routes::load_catalog_snapshot;
use catalog_routes::mark_catalog_scan_failed;
use catalog_routes::move_catalog_datasets;
#[cfg(test)]
use catalog_routes::move_catalog_paths;
use catalog_routes::persist_live_catalog_snapshot;
#[cfg(test)]
use catalog_routes::plate_detail;
use catalog_routes::publish_catalog_path;
use catalog_routes::refresh_dataset_metadata_catalog;
use catalog_routes::rescan_datasets;
use catalog_routes::rescan_datasets_impl;
use catalog_routes::restore_persisted_catalog;
#[cfg(test)]
use catalog_routes::validate_catalog_components;

mod sam_routes;
use sam_routes::apply_sam_image_recipe;
use sam_routes::clear_sam_work_area;
use sam_routes::create_sam_mask_session;
use sam_routes::create_sam_work_area;
use sam_routes::delete_sam_mask_session;
use sam_routes::delete_sam_work_area;
use sam_routes::get_sam_work_area;
use sam_routes::get_sam_work_area_preview;
use sam_routes::list_sam_work_areas;
use sam_routes::patch_sam_mask_session;
use sam_routes::sam_accept;
use sam_routes::sam_cancel_propagation;
use sam_routes::sam_commit_propagation;
use sam_routes::sam_correct_propagation;
use sam_routes::sam_preview;
use sam_routes::sam_propagation_slice;
use sam_routes::sam_propagation_status;
use sam_routes::sam_start_propagation;
use sam_routes::update_sam_work_area;

struct OwnedSamXySlice {
    z: usize,
    width: usize,
    height: usize,
    origin_xy: [f64; 2],
    extent_xy: [f64; 2],
    runs: Vec<u32>,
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

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogRescanQuery {
    #[serde(default)]
    full: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogSnapshot {
    version: u32,
    datasets: BTreeMap<String, String>,
    overlays: BTreeMap<String, String>,
}

mod collection_routes;
use collection_routes::get_collection;
use collection_routes::get_collection_embedding;
use collection_routes::get_collection_object_crop;
use collection_routes::list_collections;
use collection_routes::lookup_collection_objects;
use collection_routes::query_collection_embedding;
use collection_routes::query_collection_histogram;
use collection_routes::refresh_collection_metadata;
use collection_routes::rescan_collections;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EmbeddingLimitQuery {
    #[serde(default = "default_collection_sample_limit")]
    limit: u32,
}

const fn default_collection_sample_limit() -> u32 {
    50_000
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

mod dataset_routes;
use dataset_routes::apply_tile_recipe;
use dataset_routes::dataset_features;
use dataset_routes::dataset_label_plane_ids;
use dataset_routes::dataset_label_plane_tile;
use dataset_routes::dataset_label_review;
use dataset_routes::dataset_label_review_item;
use dataset_routes::dataset_label_tile;
use dataset_routes::dataset_label_value;
use dataset_routes::dataset_lineage_annotations;
use dataset_routes::dataset_object_export;
use dataset_routes::dataset_object_gate_evaluate;
use dataset_routes::dataset_object_gate_plot;
use dataset_routes::dataset_object_item;
use dataset_routes::dataset_object_review;
use dataset_routes::dataset_object_row;
use dataset_routes::dataset_objects;
use dataset_routes::dataset_plane_profile;
use dataset_routes::dataset_plane_tile;
use dataset_routes::dataset_region_counts;
use dataset_routes::dataset_segment_info;
use dataset_routes::dataset_segment_map;
use dataset_routes::dataset_segmentation_trash;
use dataset_routes::dataset_thumbnail;
use dataset_routes::dataset_tracking_band;
use dataset_routes::dataset_tracking_lineage;
use dataset_routes::dataset_tracking_overview;
use dataset_routes::dataset_tracking_resolve;
use dataset_routes::dataset_tracking_series;
use dataset_routes::dataset_tracking_series_batch;
use dataset_routes::dataset_tracking_track;
use dataset_routes::dataset_tracking_trails;
use dataset_routes::dataset_xy_tile;
use dataset_routes::detach_dataset_fragment;
use dataset_routes::merge_dataset_segments;
use dataset_routes::mutate_dataset_label_review;
use dataset_routes::mutate_dataset_lineage_annotations;
use dataset_routes::mutate_dataset_object_review;
use dataset_routes::mutate_dataset_object_review_from_gate;
use dataset_routes::mutate_dataset_tracking;
use dataset_routes::paint_dataset_label;
#[cfg(test)]
use dataset_routes::parse_profile_channels;
#[cfg(test)]
use dataset_routes::parse_xy_tile_windows;
use dataset_routes::read_zarr_asset;
use dataset_routes::redo_dataset_segment_map;
use dataset_routes::restore_dataset_segmentation;
use dataset_routes::split_dataset_segment;
use dataset_routes::trash_dataset_segmentation;
use dataset_routes::undo_dataset_segment_map;
use dataset_routes::XY_TILE_EDGE;

#[derive(Deserialize)]
struct LabelValueQuery {
    x: u32,
    y: u32,
    #[serde(default)]
    z: u32,
    #[serde(default)]
    t: u32,
}

#[derive(Deserialize)]
struct RegionQuery {
    label: String,
    objects: String,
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

#[derive(Default, Deserialize)]
struct ThumbnailQuery {
    side: Option<u32>,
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

mod catalog_discovery;
use catalog_discovery::build_incremental_registry;
use catalog_discovery::dataset_list_entries;
#[cfg(test)]
use catalog_discovery::discover_catalog_source;
use catalog_discovery::facts_declare_multiscales;
use catalog_discovery::facts_declare_overlay;
use catalog_discovery::facts_overlay_source;
use catalog_discovery::hydrate_dataset_metadata;
use catalog_discovery::is_dataset_name;
use catalog_discovery::parse_catalog_sources;
use catalog_discovery::parse_dataset_registry;
use catalog_discovery::parse_job_output_roots;
use catalog_discovery::read_group_facts;
use catalog_discovery::unified_dataset_name;
use catalog_discovery::unique_catalog_source_id;
use catalog_discovery::walk_catalog_subtree;
use catalog_discovery::with_overlay_entries;
use catalog_discovery::zarr_asset_path;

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

mod render_routes;
#[cfg(test)]
use render_routes::admit_pending;
#[cfg(test)]
use render_routes::close_render_session;
#[cfg(test)]
use render_routes::dataset_xyz_extent;
#[cfg(test)]
use render_routes::enqueue_render;
use render_routes::frame_socket;
use render_routes::render_dispatcher;
use render_routes::render_frame;
#[cfg(test)]
use render_routes::request_crosshair;
#[cfg(test)]
use render_routes::resolve_frame_dataset;
use render_routes::session_object_markers;
#[cfg(test)]
use render_routes::validate_frame_extent;
use render_routes::validate_render_extent;
use render_routes::SESSION_CLOSED_MESSAGE;
#[cfg(test)]
use render_routes::SUPERSEDED_MESSAGE;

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

mod palace_native_service;
use palace_native_service::PalaceNativeService;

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

mod prepared_scene_builder;
use prepared_scene_builder::PreparedSceneBuilder;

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

mod pending_jobs;
use pending_jobs::PendingJobs;

#[cfg(test)]
mod tests;
