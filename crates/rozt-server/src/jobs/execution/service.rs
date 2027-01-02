use crate::batch_backend::{BackendLaunch, BatchBackend, ComputeBackendId, JobExecutionBackend};
use crate::jobs::admission::leases::DatasetLeaseGuard;
use crate::jobs::definitions::{
    model::{ExternalExecution, JobDefinitionDescriptor, SeparateOutputStaging},
    registry::DefinitionRegistry,
};
use crate::jobs::repository::artifact_ownership::{
    capability_child_path, clone_dataset_for_output, prepare_bead_overlay, remove_owned_tree,
    validate_output_paths, verify_attempt_owner,
};
use crate::jobs::repository::domain::JobOutputRoot;
use crate::jobs::repository::{
    domain::ResolvedJobInput,
    persistence::{append_text, now_ms, write_json_atomic},
    policy::OUTPUT_OWNER_FILE,
};
#[cfg(feature = "job-convert")]
use rozt_protocol::ConvertOmeZarrJobPayload;
use rozt_protocol::{DatasetAccess, JobManifest, PinnedDatasetInput};
use rozt_protocol::{
    InspectDatasetJobPayload, JobEvent, JobOutputConflictPolicy, JobProgress, JobResources,
    MovieRenderJobPayload, PinnedDatasetLocator,
};
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "job-convert")]
use std::sync::atomic::AtomicU64;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};
use tokio::sync::OwnedSemaphorePermit;

#[derive(Clone)]
pub(crate) struct ExecutionJob {
    pub(crate) manifest: JobManifest,
    pub(crate) cancel: Arc<AtomicBool>,
}

/// Installed-definition capabilities used while launching a durable job. Execution receives this
/// authority from store composition and cannot reach admission or registry globals.
#[derive(Clone, Copy)]
pub(crate) struct ExecutionDefinitionAuthority {
    registry: &'static DefinitionRegistry,
}

impl ExecutionDefinitionAuthority {
    pub(crate) const fn new(registry: &'static DefinitionRegistry) -> Self {
        Self { registry }
    }

    fn persisted_descriptor(
        self,
        manifest: &JobManifest,
    ) -> Result<JobDefinitionDescriptor, String> {
        self.registry
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)
    }

    fn descriptor(self, definition_id: &str) -> Result<JobDefinitionDescriptor, String> {
        self.registry.descriptor(definition_id)
    }

    fn external_execution(self, definition_id: &str) -> Result<Option<ExternalExecution>, String> {
        self.registry.external_execution(definition_id)
    }
}

pub(crate) trait ExecutionPort: Clone + Send + Sync + 'static {
    fn root(&self) -> &Path;
    fn execution_definitions(&self) -> ExecutionDefinitionAuthority;
    fn scientific_sessions(
        &self,
    ) -> Result<crate::session_store::ScientificSessionProvider, String>;
    fn job(&self, id: &str) -> Result<ExecutionJob, String>;
    fn refresh_work(&self, id: &str);
    fn install_pinned_inputs(
        &self,
        id: &str,
        inputs: Vec<PinnedDatasetInput>,
    ) -> Result<JobManifest, String>;
    fn acquire_dataset_leases(
        &self,
        inputs: &[PinnedDatasetInput],
    ) -> impl Future<Output = Result<Vec<DatasetLeaseGuard>, String>> + Send;
    fn validate_input(&self, input: &PinnedDatasetInput) -> Result<(), String>;
    fn resolve_execution(&self, manifest: &JobManifest) -> Result<JobExecutionBackend, String>;
    fn execute_embedded<'a>(
        &'a self,
        definition: &'a str,
        id: &'a str,
        input: &'a ResolvedJobInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
    fn complete_failed_attempt(&self, id: &str, message: String) -> Result<(), String>;
    fn complete_cancellation(&self, id: &str) -> Result<(), String>;
    fn cancel_requested(&self, id: &str) -> Result<bool, String>;
    fn check_cancelled(&self, id: &str) -> Result<(), String>;
    fn claim_execution_start(&self, id: &str, message: &str) -> Result<(), String>;
    fn acquire_local_slot(
        &self,
    ) -> impl Future<Output = Result<OwnedSemaphorePermit, String>> + Send;
    fn acquire_local_resources(
        &self,
        resources: &JobResources,
    ) -> impl Future<Output = Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), String>> + Send;
    fn update(
        &self,
        id: &str,
        event: JobEvent,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String>;
    fn update_progress(
        &self,
        id: &str,
        phase: &str,
        completed: u64,
        total: u64,
        message: &str,
    ) -> Result<(), String>;
    fn progress(&self, id: &str) -> Result<JobProgress, String>;
    fn finish_succeeded_from_result(&self, id: &str) -> Result<(), String>;
    fn backend(&self, manifest: &JobManifest) -> Result<Arc<dyn BatchBackend>, String>;
    fn append_environment(
        &self,
        manifest: &JobManifest,
        input: &ResolvedJobInput,
        environment: &mut Vec<(OsString, OsString)>,
    ) -> Result<(), String>;
    fn configured_output_root(&self, id: &str) -> Option<&JobOutputRoot>;
}

#[cfg(feature = "job-convert")]
#[derive(Clone)]
struct ExecutionConversionProgress<P> {
    store: P,
    id: String,
    cancel: Arc<AtomicBool>,
    last_persisted_at_ms: Arc<AtomicU64>,
}

#[cfg(feature = "job-convert")]
impl<P: ExecutionPort> img2omezarr::convert::progress::ProgressSink
    for ExecutionConversionProgress<P>
{
    fn series_started(&self, series: usize, levels: usize, chunks: usize) {
        let _ = self.store.update_progress(
            &self.id,
            "converting",
            0,
            chunks.max(1) as u64,
            &format!("Converting series {series} across {levels} pyramid levels"),
        );
    }

    fn chunk_finished(&self, series: usize, level: usize, done: usize, total: usize) {
        let now = now_ms();
        let last = self.last_persisted_at_ms.load(Ordering::Relaxed);
        if done < total && now.saturating_sub(last) < 250 {
            return;
        }
        if done < total
            && self
                .last_persisted_at_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        self.last_persisted_at_ms.store(now, Ordering::Relaxed);
        let _ = self.store.update_progress(
            &self.id,
            "converting",
            done as u64,
            total.max(1) as u64,
            &format!("Series {series}, pyramid level {level}"),
        );
    }

    fn message(&self, message: &str) {
        if let Ok(progress) = self.store.progress(&self.id) {
            let _ = self.store.update_progress(
                &self.id,
                &progress.phase,
                progress.completed,
                progress.total,
                message,
            );
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

pub(crate) struct JobExecution;

impl JobExecution {
    pub(in super::super) async fn run_job<P: ExecutionPort>(
        store: &P,
        id: String,
        input: ResolvedJobInput,
    ) {
        let Ok(job) = store.job(&id) else { return };
        let manifest = job.manifest;
        let descriptor = match store
            .execution_definitions()
            .persisted_descriptor(&manifest)
        {
            Ok(descriptor) => descriptor,
            Err(message) => {
                let _ = store.complete_failed_attempt(&id, message);
                return;
            }
        };
        let mut pinned_inputs = if manifest.inputs.is_empty() {
            match manifest.input_dataset_version {
                Some(expected_version) => vec![PinnedDatasetInput {
                    dataset_id: manifest.input_dataset.clone(),
                    expected_version,
                    locator: PinnedDatasetLocator {
                        image_root: input.input_root.clone(),
                        feature_root: input.feature_root.clone(),
                    },
                    source_revision: format!("publication:{}", expected_version.get()),
                    access: DatasetAccess::Read,
                }],
                // Explicit V1 compatibility: upload conversions never had a catalog dataset pin.
                None if !descriptor.pins_catalog_input => Vec::new(),
                None => {
                    let _ = store.complete_failed_attempt(
                        &id,
                        "legacy unpinned job cannot execute; retry it to capture current dataset inputs"
                            .into(),
                    );
                    return;
                }
            }
        } else {
            manifest.inputs.clone()
        };
        // V1 manifests stored roots in launch/input.json. Hydrate that legacy representation once
        // at the persistence boundary; newly admitted manifests already own every locator.
        let mut upgraded_legacy_pins = manifest.inputs.is_empty();
        for (index, pinned) in pinned_inputs.iter_mut().enumerate() {
            if pinned.locator.image_root.as_os_str().is_empty() {
                upgraded_legacy_pins = true;
                let image_root = if index == 0 {
                    input.input_root.clone()
                } else {
                    input
                        .additional_input_roots
                        .get(index - 1)
                        .cloned()
                        .unwrap_or_default()
                };
                pinned.locator = PinnedDatasetLocator {
                    image_root: image_root.clone(),
                    feature_root: if index == 0 {
                        input.feature_root.clone()
                    } else {
                        image_root
                    },
                };
            }
            if pinned.source_revision.is_empty() {
                upgraded_legacy_pins = true;
                pinned.source_revision = format!("publication:{}", pinned.expected_version.get());
            }
        }
        if upgraded_legacy_pins {
            let upgraded_manifest = match store.install_pinned_inputs(&id, pinned_inputs.clone()) {
                Ok(manifest) => manifest,
                Err(message) => {
                    let _ = store.complete_failed_attempt(&id, message);
                    return;
                }
            };
            if let Err(message) = write_json_atomic(
                &store.root().join(&id).join("manifest.json"),
                &upgraded_manifest,
            ) {
                let _ = store.complete_failed_attempt(
                    &id,
                    format!("persist upgraded input pins: {message}"),
                );
                return;
            }
        }
        // Stable-order leases close the validation/use race and avoid deadlocks for multi-input
        // jobs. Guards deliberately live until execution and publication have finished.
        let _dataset_leases = match store.acquire_dataset_leases(&pinned_inputs).await {
            Ok(guards) => guards,
            Err(message) => {
                let _ = store.complete_failed_attempt(&id, message);
                return;
            }
        };
        for input in &pinned_inputs {
            if input.locator.image_root.as_os_str().is_empty() {
                let _ = store.complete_failed_attempt(
                    &id,
                    format!("input dataset {} has no durable locator", input.dataset_id),
                );
                return;
            }
            let expected_revision = format!("publication:{}", input.expected_version.get());
            if input.source_revision != expected_revision {
                let _ = store.complete_failed_attempt(
                    &id,
                    format!(
                        "input dataset {} source revision {:?} does not match pinned publication {}",
                        input.dataset_id, input.source_revision, input.expected_version.get()
                    ),
                );
                return;
            }
            if let Err(message) = store.validate_input(input) {
                let _ = store.complete_failed_attempt(&id, message);
                return;
            }
        }
        let result = match store.job(&id) {
            Ok(job) => match store.resolve_execution(&job.manifest) {
                Ok(JobExecutionBackend::Embedded(_)) => {
                    store
                        .execute_embedded(&job.manifest.definition_id, &id, &input)
                        .await
                }
                Ok(JobExecutionBackend::Batch(_)) => {
                    Self::run_external_backend(store, &id, &input).await
                }
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        if let Err(message) = result {
            let cancelling = message == "cancelled" || store.cancel_requested(&id).unwrap_or(false);
            if cancelling {
                let _ = store.complete_cancellation(&id);
            } else {
                let _ = store.complete_failed_attempt(&id, message);
            }
        }
    }

    pub(in super::super) async fn run_embedded_inspection<P: ExecutionPort>(
        store: &P,
        id: &str,
        input_root: &Path,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for an embedded execution slot")?;
        let _permit = store.acquire_local_slot().await?;
        store.check_cancelled(id)?;
        let job = store.job(id)?;
        let _resource_permits = store
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        store.check_cancelled(id)?;
        let payload: InspectDatasetJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored dataset.inspect payload is invalid: {error}"))?;
        let directory = store.root().join(id);
        write_json_atomic(
            &directory.join("launch/intent.json"),
            &json!({"atMs":now_ms(),"backend":ComputeBackendId::EMBEDDED_LOCAL.as_str()}),
        )?;
        store.update(
            id,
            JobEvent::ExecutionStarted,
            "running",
            0,
            1,
            "Embedded job is running",
        )?;
        let progress_path = directory.join("progress/blockflow.jsonl");
        let input_root = input_root.to_owned();
        let cancel = job.cancel.clone();
        let maximum_memory_per_node = job.manifest.resources.maximum_memory_per_node;
        let manifest = job.manifest;
        let execution = tokio::task::spawn_blocking(move || {
            let cancelled = || cancel.load(Ordering::Acquire);
            crate::inspect_job::run(
                crate::inspect_job::JobContext {
                    job_dir: &directory,
                    progress_path: &progress_path,
                    manifest: &manifest,
                    input_root: &input_root,
                    maximum_memory_per_node,
                    cancelled: &cancelled,
                },
                payload,
            )
            .map(|scan| (scan, directory, input_root))
        })
        .await
        .map_err(|error| format!("embedded job stopped: {error}"))?;
        let (scan, directory, input_root) = match execution {
            Ok(result) => result,
            Err(message) if message == "cancelled" => return Err(message),
            Err(message) => return Err(message),
        };
        if store.cancel_requested(id)? {
            return Err("cancelled".into());
        }
        append_text(
            &directory.join("stdout.log"),
            &format!(
                "dataset={}\nfiles={}\nbytes={}\nmaximum_memory_per_node={}\n",
                input_root.display(),
                scan.files,
                scan.bytes,
                maximum_memory_per_node
            ),
        )?;
        store.finish_succeeded_from_result(id)
    }

    pub(in super::super) async fn run_embedded_movie<P: ExecutionPort>(
        store: &P,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for a movie rendering slot")?;
        let _permit = store.acquire_local_slot().await?;
        store.check_cancelled(id)?;
        let job = store.job(id)?;
        let _resource_permits = store
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        let payload: MovieRenderJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored movie.render payload is invalid: {error}"))?;
        let directory = store.root().join(id);
        write_json_atomic(
            &directory.join("launch/intent.json"),
            &json!({"atMs":now_ms(),"backend":ComputeBackendId::EMBEDDED_LOCAL.as_str()}),
        )?;
        let total = payload.settings.frame_count(
            payload
                .project
                .as_ref()
                .map_or(0.0, |project| project.duration_seconds),
        );
        store.update(
            id,
            JobEvent::ExecutionStarted,
            "rendering",
            0,
            total,
            "Rendering movie frames",
        )?;
        let worker_store = store.clone();
        let worker_id = id.to_owned();
        let input_root = input.input_root.clone();
        let feature_root = if input.feature_root.as_os_str().is_empty() {
            input.input_root.clone()
        } else {
            input.feature_root.clone()
        };
        let additional_input_roots = input.additional_input_roots.clone();
        let movie_annotations = input.movie_annotations.clone().unwrap_or_default();
        let scientific_sessions = store.scientific_sessions()?;
        let cancel = job.cancel.clone();
        tokio::task::spawn_blocking(move || {
            let progress_store = worker_store.clone();
            let progress_id = worker_id.clone();
            crate::movie_job::run(
                crate::movie_job::MovieJobContext {
                    job_id: &worker_id,
                    job_dir: &directory,
                    input_root: &input_root,
                    feature_root: &feature_root,
                    additional_input_roots: &additional_input_roots,
                    annotations: &movie_annotations,
                    scientific_sessions: &scientific_sessions,
                    cancel,
                    progress: &move |phase, completed, total, message| {
                        progress_store.update_progress(
                            &progress_id,
                            phase,
                            completed,
                            total,
                            message,
                        )
                    },
                },
                payload,
            )
        })
        .await
        .map_err(|error| format!("movie rendering stopped: {error}"))??;
        store.check_cancelled(id)?;
        store.finish_succeeded_from_result(id)
    }

    #[cfg(feature = "job-convert")]
    pub(in super::super) async fn run_embedded_conversion<P: ExecutionPort>(
        store: &P,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for a conversion slot")?;
        let _slot = store.acquire_local_slot().await?;
        let job = store.job(id)?;
        let _resources = store
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        store.check_cancelled(id)?;
        let payload: ConvertOmeZarrJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored conversion payload is invalid: {error}"))?;
        let staging_root = Self::prepare_execution_root(store, id, input)?;
        let conversion_root = staging_root.join(".conversion-data");
        let source = input.input_root.join(&payload.input_file);
        if !source.is_file() {
            return Err(format!(
                "uploaded input file does not exist: {}",
                source.display()
            ));
        }
        store.update(
            id,
            JobEvent::ExecutionStarted,
            "converting",
            0,
            1,
            "Reading image metadata",
        )?;
        let worker_store = store.clone();
        let worker_id = id.to_owned();
        let cancel = job.cancel.clone();
        let maximum_workers =
            usize::try_from(job.manifest.resources.cpus_per_node.max(1)).unwrap_or(1);
        let report = tokio::task::spawn_blocking(move || {
            use img2omezarr::convert::config::{
                CompressionCodec, CompressionSettings, ConversionSettings, ConvertJob,
                Downsampling, NgffVersion, OutputTarget, ReaderChoice, ResolutionPolicy,
                SeriesSelection,
            };
            let compression = match payload.compression {
                rozt_protocol::ConversionCompression::Zstd => CompressionCodec::Zstd,
                rozt_protocol::ConversionCompression::Blosc => CompressionCodec::Blosc,
                rozt_protocol::ConversionCompression::None => CompressionCodec::None,
            };
            let downsampling = match payload.downsampling {
                rozt_protocol::ConversionDownsampling::Nearest => Downsampling::Nearest,
                rozt_protocol::ConversionDownsampling::Average => Downsampling::Average,
            };
            let series = payload
                .series
                .iter()
                .copied()
                .map(|index| {
                    usize::try_from(index)
                        .map_err(|_| "series index exceeds this platform".to_owned())
                })
                .collect::<Result<Vec<_>, String>>()?;
            let chunk_zyx = payload
                .chunk_zyx
                .map(usize::try_from)
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "conversion chunk shape exceeds this platform")?;
            let settings = ConversionSettings {
                ngff_version: NgffVersion::V05,
                series: if payload.series.is_empty() {
                    SeriesSelection::All
                } else {
                    SeriesSelection::Indices(series)
                },
                tile_width: chunk_zyx[2],
                tile_height: chunk_zyx[1],
                chunk_depth: chunk_zyx[0],
                resolution_policy: ResolutionPolicy::TargetMinSize(payload.target_min_size),
                downsampling,
                compression: CompressionSettings {
                    codec: compression,
                    level: Some(payload.compression_level),
                },
                overwrite: false,
                write_omero_metadata: true,
                write_ome_xml: true,
                max_workers: maximum_workers,
                positions: Default::default(),
                // The job's requested chunk shape is authoritative; source-native chunking
                // and per-chunk readback stay off so ROZT conversions behave as before.
                source_chunks: false,
                verify: false,
                reader: ReaderChoice::Auto,
            };
            let progress = ExecutionConversionProgress {
                store: worker_store,
                id: worker_id,
                cancel,
                last_persisted_at_ms: Arc::new(AtomicU64::new(0)),
            };
            img2omezarr::convert::convert_many(
                vec![ConvertJob {
                    input: source,
                    output: OutputTarget::Local(conversion_root),
                }],
                settings,
                progress,
            )
            .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| format!("image conversion stopped: {error}"))??;
        store.check_cancelled(id)?;
        let converted = staging_root.join(".conversion-data");
        for entry in
            fs::read_dir(&converted).map_err(|error| format!("read converted output: {error}"))?
        {
            let entry = entry.map_err(|error| format!("read converted output entry: {error}"))?;
            fs::rename(entry.path(), staging_root.join(entry.file_name()))
                .map_err(|error| format!("finalize converted output: {error}"))?;
        }
        fs::remove_dir(&converted).map_err(|error| format!("finalize conversion: {error}"))?;
        write_json_atomic(
            &store.root().join(id).join("result.json"),
            &json!({
                "seriesWritten": report.first().map(|report| report.series_written.clone()).unwrap_or_default(),
                "inputFile": payload.input_file,
            }),
        )?;
        store.finish_succeeded_from_result(id)
    }

    pub(in super::super) async fn run_external_backend<P: ExecutionPort>(
        store: &P,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for a batch submission slot")?;
        let manifest = store.job(id)?.manifest;
        if store
            .execution_definitions()
            .external_execution(&manifest.definition_id)?
            .is_none()
        {
            return Err(format!(
                "definition {} has no external runner",
                manifest.definition_id
            ));
        }
        let execution_backend = store.backend(&manifest)?;
        execution_backend.validate(&manifest)?;
        let resources = manifest.resources.clone();
        let _local_admission = if execution_backend.uses_local_admission() {
            let slot = store.acquire_local_slot().await?;
            let resources = store.acquire_local_resources(&resources).await?;
            Some((slot, resources))
        } else {
            None
        };
        store.check_cancelled(id)?;
        let preparation_store = store.clone();
        let preparation_id = id.to_owned();
        let preparation_input = input.clone();
        let execution_root = tokio::task::spawn_blocking(move || {
            Self::prepare_execution_root(&preparation_store, &preparation_id, &preparation_input)
        })
        .await
        .map_err(|error| format!("separate output preparation stopped: {error}"))??;
        store.check_cancelled(id)?;
        let directory = store.root().join(id);
        let manifest_path = directory.join("manifest.json");
        let progress_path = directory.join("progress/blockflow.jsonl");
        let mut environment: Vec<(OsString, OsString)> = vec![
            ("ROZT_JOB_ID".into(), manifest.id.clone().into()),
            (
                "ROZT_MAX_MEMORY_PER_NODE_BYTES".into(),
                resources.maximum_memory_per_node.to_string().into(),
            ),
            (
                "ROZT_COMPUTE_PROFILE_ID".into(),
                resources.profile_id.clone().into(),
            ),
            (
                "ROZT_CPUS_PER_NODE".into(),
                resources.cpus_per_node.to_string().into(),
            ),
            (
                "ROZT_GPUS_PER_NODE".into(),
                resources.gpus_per_node.to_string().into(),
            ),
            (
                "ROZT_WALL_TIME_SECONDS".into(),
                resources.wall_time_seconds.to_string().into(),
            ),
            (
                "ROZT_SCRATCH_BYTES".into(),
                resources.scratch_bytes.to_string().into(),
            ),
        ];
        store.append_environment(&manifest, input, &mut environment)?;
        if let Some(gpu_kind) = &resources.gpu_kind {
            environment.push(("ROZT_GPU_KIND".into(), gpu_kind.clone().into()));
        }
        write_json_atomic(
            &directory.join("launch/intent.json"),
            &json!({"atMs": now_ms(), "backend": execution_backend.id()}),
        )?;
        let mut launched = execution_backend.submit(BackendLaunch {
            manifest_path,
            input_root: execution_root,
            progress_path,
            stdout_path: directory.join("stdout.log"),
            stderr_path: directory.join("stderr.log"),
            environment,
        })?;
        write_json_atomic(&directory.join("launch/backend.json"), &launched.handle)?;
        let running_message = execution_backend.running_message();
        if let Err(error) = store.update(
            id,
            JobEvent::ExecutionStarted,
            "running",
            0,
            1,
            running_message,
        ) {
            if error != "cancelled" {
                return Err(error);
            }
            let cancel_error = execution_backend.cancel(&launched.handle).err();
            let exit = launched.wait().await?;
            if let Some(error) = cancel_error {
                append_text(
                    &directory.join("stderr.log"),
                    &format!(
                        "backend cancellation request failed, but termination was observed as {}: {error}\n",
                        exit.description
                    ),
                )?;
            }
            return Err("cancelled".into());
        }
        // Progress IO must never delay observing process exit.
        let observe = async {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let observer = store.clone();
                let job = id.to_owned();
                let _ = tokio::task::spawn_blocking(move || observer.refresh_work(&job)).await;
            }
        };
        let exit = tokio::select! {
            result = launched.wait() => result?,
            _ = observe => unreachable!("progress observer only stops with the job"),
        };
        if store.cancel_requested(id)? {
            return Err("cancelled".into());
        }
        if !exit.success {
            return Err(format!("backend runner exited with {}", exit.description));
        }
        store.finish_succeeded_from_result(id)
    }

    pub(in super::super) fn prepare_execution_root<P: ExecutionPort>(
        store: &P,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<PathBuf, String> {
        let Some(output) = &input.separate_output else {
            return Ok(input.input_root.clone());
        };
        let parent = output
            .staging_root
            .parent()
            .ok_or("separate output staging has no parent")?;
        let configured_root = store
            .configured_output_root(&output.configured_root_id)
            .ok_or("separate output root is no longer configured")?;
        let capability = validate_output_paths(
            configured_root,
            parent,
            [
                &output.destination_root,
                &output.staging_root,
                &output.backup_root,
            ],
            true,
        )?;
        let staging_root = capability_child_path(capability.as_ref(), &output.staging_root)?;
        let destination_root =
            capability_child_path(capability.as_ref(), &output.destination_root)?;
        if staging_root.exists() {
            verify_attempt_owner(&staging_root, id)?;
            return Ok(output.staging_root.clone());
        }
        if output.conflict_policy == JobOutputConflictPolicy::Fail && destination_root.exists() {
            return Err(format!(
                "separate output appeared after submission: {}",
                output.destination_root.display()
            ));
        }
        let manifest = store.job(id)?.manifest;
        let staging = store
            .execution_definitions()
            .descriptor(&manifest.definition_id)?
            .separate_output_staging;
        if staging != SeparateOutputStaging::CloneInput {
            match capability.as_ref() {
                Some(capability) => capability.create_child_directory(
                    output
                        .staging_root
                        .file_name()
                        .ok_or("separate output staging has no child name")?,
                ),
                None => fs::create_dir(&output.staging_root).map_err(|error| error.to_string()),
            }
            .map_err(|error| format!("create {}: {error}", output.staging_root.display()))?;
            write_json_atomic(
                &staging_root.join(OUTPUT_OWNER_FILE),
                &json!({"schema":"rozt.job-output-owner/v1","jobId":id}),
            )?;
            if staging == SeparateOutputStaging::BeadOverlay {
                prepare_bead_overlay(
                    &staging_root,
                    &input.input_root,
                    &manifest.id,
                    manifest.input_dataset.as_str(),
                    manifest.definition_version,
                )?;
            }
            return Ok(output.staging_root.clone());
        }
        if let Err(error) = clone_dataset_for_output(&input.input_root, &staging_root, id, || {
            store.cancel_requested(id).unwrap_or(true)
        }) {
            let _ = remove_owned_tree(&staging_root, id);
            return Err(error);
        }
        Ok(output.staging_root.clone())
    }
}
