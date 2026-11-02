use super::{
    capability_child_path, clone_dataset_for_output, fs, json, prepare_bead_overlay,
    remove_owned_tree, validate_output_paths, verify_attempt_owner, Arc, AtomicU64, BackendLaunch,
    InspectDatasetJobPayload, JobEvent, JobExecutionBackend, JobOutputConflictPolicy, JobStore,
    MovieRenderJobPayload, Ordering, OsString, Path, PathBuf, PinnedDatasetLocator,
};
#[cfg(feature = "job-convert")]
use super::{ConversionJobProgress, ConvertOmeZarrJobPayload};
use crate::jobs::store::{
    definition_model::SeparateOutputStaging,
    definition_registry::{definition_descriptor, DEFINITION_REGISTRY},
    model::ResolvedJobInput,
    persistence::{append_text, now_ms, write_json_atomic},
    store_policy::OUTPUT_OWNER_FILE,
    ComputeBackendId,
};
use newvolim_protocol::{DatasetAccess, PinnedDatasetInput};

pub(super) struct JobExecution;

impl JobExecution {
    pub(in super::super) async fn run_job(store: &JobStore, id: String, input: ResolvedJobInput) {
        let manifest = store
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&id).map(|job| job.manifest.clone()));
        let Some(manifest) = manifest else { return };
        let descriptor = match DEFINITION_REGISTRY
            .persisted_descriptor(&manifest.definition_id, manifest.definition_version)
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
            let upgraded_manifest = {
                let mut jobs = match store.lock() {
                    Ok(jobs) => jobs,
                    Err(message) => {
                        let _ = store.complete_failed_attempt(&id, message);
                        return;
                    }
                };
                let Some(job) = jobs.get_mut(&id) else { return };
                job.manifest.inputs = pinned_inputs.clone();
                job.manifest.clone()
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
        let _dataset_leases = match store.dataset_leases.acquire(&pinned_inputs).await {
            Ok(guards) => guards,
            Err(message) => {
                let _ = store.complete_failed_attempt(&id, message);
                return;
            }
        };
        let validator = store
            .input_version_validator
            .get()
            .cloned()
            .ok_or_else(|| "dataset version validator is not configured".to_owned());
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
            let validation = validator.clone().and_then(|validator| {
                validator(&input.dataset_id, input.expected_version.into()).map_err(|message| {
                    format!(
                        "input dataset {} changed before execution (expected publication {}): {message}",
                        input.dataset_id.0, input.expected_version.get()
                    )
                })
            });
            if let Err(message) = validation {
                let _ = store.complete_failed_attempt(&id, message);
                return;
            }
        }
        let backend = store
            .lock()
            .ok()
            .and_then(|jobs| jobs.get(&id).map(|job| job.manifest.clone()));
        let result = match backend {
            Some(manifest) => match store
                .backends
                .resolve_execution(&manifest.backend, manifest.backend_version)
            {
                Ok(JobExecutionBackend::Embedded(_)) => {
                    let definition = store.lock().ok().and_then(|jobs| {
                        jobs.get(&id).map(|job| job.manifest.definition_id.clone())
                    });
                    match definition.as_deref() {
                        Some(definition) => {
                            match DEFINITION_REGISTRY.embedded_execution(definition) {
                                Ok(Some(execute)) => execute(store, &id, &input).await,
                                Ok(None) => Err("job has no embedded handler".into()),
                                Err(error) => Err(error),
                            }
                        }
                        None => Err("job disappeared".into()),
                    }
                }
                Ok(JobExecutionBackend::Batch(_)) => store.run_external_backend(&id, &input).await,
                Err(error) => Err(error),
            },
            None => Err("job disappeared".into()),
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

    pub(in super::super) async fn run_embedded_inspection(
        store: &JobStore,
        id: &str,
        input_root: &Path,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for an embedded execution slot")?;
        let _permit = store
            .local_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "embedded execution admission is closed".to_owned())?;
        store.check_cancelled(id)?;
        let job = store.lock()?.get(id).cloned().ok_or("job disappeared")?;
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

    pub(in super::super) async fn run_embedded_movie(
        store: &JobStore,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for a movie rendering slot")?;
        let _permit = store
            .local_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "embedded execution admission is closed".to_owned())?;
        store.check_cancelled(id)?;
        let job = store.lock()?.get(id).cloned().ok_or("job disappeared")?;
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
    pub(in super::super) async fn run_embedded_conversion(
        store: &JobStore,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for a conversion slot")?;
        let _slot = store
            .local_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "embedded execution admission is closed".to_owned())?;
        let job = store.lock()?.get(id).cloned().ok_or("job disappeared")?;
        let _resources = store
            .acquire_local_resources(&job.manifest.resources)
            .await?;
        store.check_cancelled(id)?;
        let payload: ConvertOmeZarrJobPayload =
            serde_json::from_value(job.manifest.payload.clone())
                .map_err(|error| format!("stored conversion payload is invalid: {error}"))?;
        let staging_root = store.prepare_execution_root(id, input)?;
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
                Downsampling, NgffVersion, OutputTarget, ResolutionPolicy, SeriesSelection,
            };
            let compression = match payload.compression {
                newvolim_protocol::ConversionCompression::Zstd => CompressionCodec::Zstd,
                newvolim_protocol::ConversionCompression::Blosc => CompressionCodec::Blosc,
                newvolim_protocol::ConversionCompression::None => CompressionCodec::None,
            };
            let downsampling = match payload.downsampling {
                newvolim_protocol::ConversionDownsampling::Nearest => Downsampling::Nearest,
                newvolim_protocol::ConversionDownsampling::Average => Downsampling::Average,
            };
            let settings = ConversionSettings {
                ngff_version: NgffVersion::V05,
                series: if payload.series.is_empty() {
                    SeriesSelection::All
                } else {
                    SeriesSelection::Indices(payload.series.clone())
                },
                tile_width: payload.chunk_zyx[2],
                tile_height: payload.chunk_zyx[1],
                chunk_depth: payload.chunk_zyx[0],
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
            };
            let progress = ConversionJobProgress {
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

    pub(in super::super) async fn run_external_backend(
        store: &JobStore,
        id: &str,
        input: &ResolvedJobInput,
    ) -> Result<(), String> {
        store.check_cancelled(id)?;
        store.claim_execution_start(id, "Waiting for a batch submission slot")?;
        let manifest = store
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared")?;
        if DEFINITION_REGISTRY
            .external_execution(&manifest.definition_id)?
            .is_none()
        {
            return Err(format!(
                "definition {} has no external runner",
                manifest.definition_id
            ));
        }
        let execution_backend = store
            .backends
            .require(&manifest.backend, manifest.backend_version)?;
        execution_backend.validate(&manifest)?;
        let resources = manifest.resources.clone();
        let _local_admission = if execution_backend.uses_local_admission() {
            let slot = store
                .local_slots
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| "local process admission is closed".to_owned())?;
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
            preparation_store.prepare_execution_root(&preparation_id, &preparation_input)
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
        if let Some(checkpoint) = &store.sam_checkpoint {
            environment.push((
                "ROZT_SAM_CHECKPOINT".into(),
                checkpoint.as_ref().as_os_str().to_owned(),
            ));
        }
        for (name, checkpoint) in [
            ("ROZT_SAM2_SMALL_CHECKPOINT", &store.sam2_small_checkpoint),
            (
                "ROZT_SAM2_BASE_PLUS_CHECKPOINT",
                &store.sam2_base_plus_checkpoint,
            ),
            ("ROZT_SAM2_LARGE_CHECKPOINT", &store.sam2_large_checkpoint),
        ] {
            if let Some(checkpoint) = checkpoint {
                environment.push((name.into(), checkpoint.as_ref().as_os_str().to_owned()));
            }
        }
        if let Some(checkpoint) = &store.sam1_checkpoint {
            environment.push((
                "ROZT_SAM1_CHECKPOINT".into(),
                checkpoint.as_ref().as_os_str().to_owned(),
            ));
        }
        environment.push((
            "ROZT_MODEL_REGISTRY".into(),
            store.model_registry_root.as_os_str().to_owned(),
        ));
        DEFINITION_REGISTRY.append_environment(store, &manifest, input, &mut environment)?;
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
        let exit = launched.wait().await?;
        if store.cancel_requested(id)? {
            return Err("cancelled".into());
        }
        if !exit.success {
            return Err(format!("backend runner exited with {}", exit.description));
        }
        store.finish_succeeded_from_result(id)
    }

    pub(in super::super) fn prepare_execution_root(
        store: &JobStore,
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
            .output_roots
            .get(&output.configured_root_id)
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
        let manifest = store
            .lock()?
            .get(id)
            .map(|job| job.manifest.clone())
            .ok_or("job disappeared while preparing output")?;
        let staging = definition_descriptor(&manifest.definition_id)?.separate_output_staging;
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
