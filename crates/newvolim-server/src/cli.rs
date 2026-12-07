use std::{net::SocketAddr, path::PathBuf};

use axum::http::HeaderValue;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
pub(crate) struct Args {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,

    /// Loopback-only default. Do not expose this service beyond a trusted boundary without an
    /// authentication, tenancy, audit, and remote-source policy.
    #[arg(long, default_value = "127.0.0.1:9876")]
    pub(crate) bind: SocketAddr,

    /// CPU bytes reserved for the long-lived Palace native renderer cache.
    #[arg(long, default_value_t = 512 * 1024 * 1024_usize)]
    pub(crate) palace_cpu_cache_bytes: usize,

    /// GPU bytes reserved for the long-lived Palace native renderer cache.
    #[arg(long, default_value_t = 512 * 1024 * 1024_u64)]
    pub(crate) palace_gpu_cache_bytes: u64,

    /// Ceiling for the Palace GPU cache when a scene needs more than `--palace-gpu-cache-bytes`
    /// (about 160 MiB per source, and more after a frame exhausts the cache). Growth is always
    /// bounded by the device's free memory less a reserve (10%, at least 1 GiB) for other
    /// processes. 0 = bounded only by the device; a value at or below the base disables growth.
    #[arg(long, default_value_t = 0_u64)]
    pub(crate) palace_gpu_cache_max_bytes: u64,

    /// Bytes of decoded source chunks kept for the browser chunk routes (2D planes and warp
    /// boxes, 3D client residency). 0 = a quarter of `--job-max-memory-per-node`, at most 512 MiB.
    #[arg(long, default_value_t = 0_u64)]
    pub(crate) source_cache_bytes: u64,

    /// Process-wide bytes that concurrent browser source-chunk requests (2D planes, warp boxes,
    /// 3D bricks) may hold at once. Each request is charged its decoded batch plus twice its
    /// response (at most 192 MiB; the 64 MiB per-request cap is fixed); a request that does not
    /// fit is answered 429 and retried by the browser. Must admit at least one maximum-size
    /// request.
    #[arg(long, default_value_t = crate::render::source_chunks::DEFAULT_CONCURRENT_SOURCE_BYTES)]
    pub(crate) source_chunk_concurrent_bytes: usize,

    /// Maximum number of Palace dataset operator graphs retained by the render worker.
    #[arg(long, default_value_t = 32)]
    pub(crate) palace_cached_datasets: usize,

    /// Palace Vulkan device index used by the persistent render worker. Repeat or provide a
    /// comma-separated list to admit several devices; one device avoids unused per-device caches.
    #[arg(long, value_delimiter = ',', default_value = "0")]
    pub(crate) palace_device: Vec<usize>,

    /// A filesystem root that clients may request datasets below. Repeat for multiple roots.
    #[arg(long)]
    pub(crate) allow_root: Vec<PathBuf>,

    /// A root below which search status sources (catalog directories written by an external
    /// search manager) may be registered. Defaults to the `--allow-root` set. Repeatable.
    #[arg(long)]
    pub(crate) search_status_root: Vec<PathBuf>,

    /// A search status source `ID=DIR`: a catalog directory (or its `status/` directory) below a
    /// search status root. Repeat for several sources.
    #[arg(long, value_name = "ID=DIR")]
    pub(crate) search_status: Vec<String>,

    /// Executable started by "external search" jobs (a search manager, or a stub for testing).
    /// The job is offered only when this is set.
    #[arg(long)]
    pub(crate) search_job_executable: Option<PathBuf>,

    /// Named Zarr dataset made available to frame and browser chunk clients as `name`. The path
    /// must be contained by an `--allow-root`. Repeat for multiple datasets.
    #[arg(long, value_name = "NAME=PATH")]
    pub(crate) dataset: Vec<String>,

    /// Recursively discover OME-Zarr image groups below this directory. The directory must be
    /// contained by an `--allow-root`. Repeat to scan multiple directory trees.
    #[arg(long, value_name = "DIR")]
    pub(crate) dataset_dir: Vec<PathBuf>,

    /// Named local catalog source. The directory is scanned recursively like `--dataset-dir`,
    /// while the stable ID and display name identify its tab in the browser. Repeat as needed.
    #[arg(long, value_name = "ID=DIR")]
    pub(crate) catalog_source: Vec<String>,

    /// Recursively discover `*.rozt-analysis/collection.json` artifacts below this directory.
    /// Repeat for multiple shared or project-specific analysis roots. When omitted, dataset and
    /// job-output roots are scanned for collections as well.
    #[arg(long, value_name = "DIR")]
    pub(crate) analysis_root: Vec<PathBuf>,

    /// Explicit browser origins allowed to read configured chunk datasets. Omit for same-origin
    /// use; wildcard CORS is never enabled by this service.
    #[arg(long)]
    pub(crate) cors_origin: Vec<HeaderValue>,

    /// Directory holding the built web page (the Trunk `dist/` of `newvolim-ui`). When given,
    /// the page is served at `/` from the same origin as the API, so a browser needs one port
    /// and no `--cors-origin`. API routes take precedence over files.
    #[arg(long, value_name = "DIR")]
    pub(crate) page_dir: Option<PathBuf>,

    /// Writable location for review overlays. Defaults to the platform user state directory,
    /// allowing source datasets to remain read-only.
    #[arg(long, value_name = "DIR")]
    pub(crate) state_dir: Option<PathBuf>,

    /// Durable job manifests, logs, and progress. Jobs remain here until explicitly cleared.
    #[arg(long, value_name = "DIR")]
    pub(crate) job_dir: Option<PathBuf>,

    /// Named server-controlled root for separate job outputs. Repeat as ID=DIR. The directory
    /// must be under an --allow-root and is included in dataset discovery.
    #[arg(long, value_name = "ID=DIR")]
    pub(crate) job_output_root: Vec<String>,

    /// Permit configured job-output paths to traverse pre-existing symbolic links. This trusts
    /// the entire linked target hierarchy, including replacement of entries by other writers.
    /// Disabled by default so browser-submitted paths remain beneath the selected physical root.
    #[arg(long)]
    pub(crate) allow_job_output_symlinks: bool,

    /// Fixed local compute-profile memory ceiling passed to jobs and cache planners.
    #[arg(long, default_value_t = 8 * 1024 * 1024 * 1024_u64)]
    pub(crate) job_max_memory_per_node: u64,

    /// CPU count recorded in the fixed local compute profile and exposed to job planners.
    #[arg(long, default_value_t = 1)]
    pub(crate) job_cpus_per_node: u32,

    /// GPU count reserved by the fixed local compute profile.
    #[arg(long, default_value_t = 0)]
    pub(crate) job_gpus_per_node: u32,

    /// Optional GPU kind recorded in job provenance.
    #[arg(long)]
    pub(crate) job_gpu_kind: Option<String>,

    /// Fixed wall-time ceiling in seconds recorded in every job manifest.
    #[arg(long, default_value_t = 86_400)]
    pub(crate) job_wall_time_seconds: u64,

    /// Fixed scratch-space allowance recorded in every job manifest.
    #[arg(long, default_value_t = 0)]
    pub(crate) job_scratch_bytes: u64,

    /// Maximum number of local job processes admitted at once.
    #[arg(long, default_value_t = 2)]
    pub(crate) job_local_concurrency: usize,

    /// Total memory available to concurrently running local jobs. Defaults to the per-job ceiling
    /// multiplied by --job-local-concurrency.
    #[arg(long)]
    pub(crate) job_local_total_memory: Option<u64>,

    /// Total GPUs available for ownership admission by local jobs. Defaults to
    /// --job-gpus-per-node.
    #[arg(long)]
    pub(crate) job_local_gpu_capacity: Option<u32>,

    /// Execute non-embedded batch jobs locally or submit them to a configured SLURM cluster.
    /// Local-process job runner executable. Defaults to `rozt-job-runner` beside this binary;
    /// an embedding host (the desktop app) names an executable that dispatches to
    /// `newvolim_server::jobs::runner::main` when `ROZT_JOB_MANIFEST` is set.
    #[arg(long, value_name = "FILE")]
    pub(crate) job_runner: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = JobBackendChoice::LocalProcess)]
    pub(crate) job_backend: JobBackendChoice,

    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_runner: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_sbatch: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_squeue: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_sacct: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_scancel: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_scontrol: Option<PathBuf>,
    #[arg(long)]
    pub(crate) slurm_cluster: Option<String>,
    #[arg(long)]
    pub(crate) slurm_partition: Option<String>,
    #[arg(long)]
    pub(crate) slurm_account: Option<String>,
    #[arg(long)]
    pub(crate) slurm_qos: Option<String>,
    #[arg(long, value_name = "FILE")]
    pub(crate) slurm_script_preamble: Option<PathBuf>,
    #[arg(long, default_value_t = 2_000)]
    pub(crate) slurm_poll_interval_ms: u64,

    /// Require login for API and WebSocket access. Authentication is disabled by default.
    #[arg(long, value_enum, default_value_t = AuthMode::Off)]
    pub(crate) auth: AuthMode,

    /// SQLite user/session database. Also used by the `users` administration commands.
    #[arg(long, value_name = "FILE")]
    pub(crate) auth_db: Option<PathBuf>,

    /// Mark the session cookie Secure. Enable when ROZT is served over HTTPS.
    #[arg(long)]
    pub(crate) secure_cookie: bool,

    #[arg(long, default_value_t = 24)]
    pub(crate) session_lifetime_hours: u64,

    /// Maximum concurrent password-verification workers for this server instance.
    #[arg(long, default_value_t = 4)]
    pub(crate) login_worker_capacity: usize,

    /// SAM2.1 Hiera Tiny checkpoint. When omitted, the inspectable development predictor is used.
    #[arg(long, value_name = "FILE")]
    pub(crate) sam_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Small checkpoint.
    #[arg(long, value_name = "FILE")]
    pub(crate) sam2_small_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Base+ checkpoint.
    #[arg(long, value_name = "FILE")]
    pub(crate) sam2_base_plus_checkpoint: Option<PathBuf>,

    /// Additional native SAM2.1 Hiera Large checkpoint.
    #[arg(long, value_name = "FILE")]
    pub(crate) sam2_large_checkpoint: Option<PathBuf>,

    /// Native SAM1 ViT-B or micro-sam ViT-B checkpoint (`.safetensors` or PyTorch `.pt`).
    #[arg(long, value_name = "FILE")]
    pub(crate) sam1_checkpoint: Option<PathBuf>,

    /// Configured Cellpose OME-Zarr executable; requires --cellpose-model.
    #[arg(long, value_name = "FILE", requires = "cellpose_model")]
    pub(crate) cellpose_job_executable: Option<PathBuf>,
    #[arg(long, value_name = "FILE", requires = "cellpose_job_executable")]
    pub(crate) cellpose_model: Option<PathBuf>,

    /// Configured StarDist OME-Zarr executable; requires --stardist-model.
    #[arg(long, value_name = "FILE", requires = "stardist_model")]
    pub(crate) stardist_job_executable: Option<PathBuf>,
    #[arg(long, value_name = "DIR", requires = "stardist_job_executable")]
    pub(crate) stardist_model: Option<PathBuf>,
    #[arg(long, value_name = "FILE", requires = "stardist_job_executable")]
    pub(crate) stardist_weights: Option<PathBuf>,

    /// Teresa registration executable used by the register-and-merge batch job.
    #[arg(long, value_name = "FILE")]
    pub(crate) registration_job_executable: Option<PathBuf>,

    /// Fixed release executable for bead-to-epithelium analysis jobs.
    #[arg(long, value_name = "FILE")]
    pub(crate) bead_job_executable: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum AuthMode {
    Off,
    Required,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum JobBackendChoice {
    LocalProcess,
    Slurm,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    Users {
        #[command(subcommand)]
        command: UserCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum UserCommand {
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
pub(crate) enum GuestCommand {
    /// Offer passwordless guest access (read-only unless `--writable`).
    Enable {
        #[arg(long)]
        writable: bool,
    },
    /// Stop offering guest access and end guest sessions.
    Disable,
}
