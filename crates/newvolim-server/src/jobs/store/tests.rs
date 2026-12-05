// rust-refactor: test-only
use super::*;
use crate::jobs::admission::leases::DatasetLeaseManager;
use crate::jobs::cleanup::port::CleanupPort;
use crate::jobs::definitions::registry::DefinitionRegistry;
use crate::jobs::repository::artifact_identity::compiled_in_server_artifact;
use crate::jobs::repository::artifact_ownership::{
    cleanup_sam_object_table_attempt, cleanup_separate_output, clone_dataset_for_output,
    prepare_bead_overlay, publish_sam_review, publish_separate_output, validate_output_paths,
};
use crate::jobs::repository::domain::{
    DatasetPublication, DatasetPublicationPhase, DatasetVersionValidator, JobOutputRoot,
    ResolvedJobInput, ResolvedSeparateOutput,
};
use crate::jobs::repository::legacy_result::{
    decode_legacy_execution_event, decode_legacy_result, LegacyDefinitionAuthority,
};
use crate::jobs::repository::output_reservation::{
    create_durable_reservation, durable_reservation_path, DurableOutputReservation,
};
use crate::jobs::repository::persistence::{now_ms, read_json, write_json_atomic};
use crate::jobs::repository::policy::OUTPUT_OWNER_FILE;
use crate::jobs::repository::upload_lease::acquire_upload_lease;
use crate::jobs::store::config::{
    JobComputeProfile, JobStoreConfig, SegmentationModels, WorkflowExecutables,
};
use fs2::FileExt;
use newvolim_protocol::{
    DatasetAccess, DatasetVersion, JobArtifactKind, JobBatchChild, JobExecutionEvent, JobId,
    JobResultDocument,
};
use std::{fs, path::PathBuf};

#[test]
fn installed_registry_has_unique_identity_and_dispatch_parity() {
    DEFINITION_REGISTRY.validate().unwrap();
    let installed = DEFINITION_REGISTRY.entries;

    if installed.is_empty() {
        return;
    }

    let duplicate = Box::leak(Box::new([installed[0], installed[0]]));
    let error = DefinitionRegistry { entries: duplicate }
        .validate()
        .unwrap_err();
    assert!(error.contains("duplicate installed job plugin identity"));

    let mut mismatched = installed[0];
    mismatched.execute_embedded = None;
    let mismatched = Box::leak(Box::new([mismatched]));
    let error = DefinitionRegistry {
        entries: mismatched,
    }
    .validate()
    .unwrap_err();
    assert!(error.contains("advertised/dispatch mismatch"));
}

#[test]
fn descriptor_registry_is_exhaustive_unique_and_versioned() {
    let descriptors = BuiltinJobDefinition::ALL
        .into_iter()
        .map(JobDefinitionDescriptor::for_kind)
        .collect::<Vec<_>>();
    assert_eq!(descriptors.len(), BuiltinJobDefinition::ALL.len());
    let ids = descriptors
        .iter()
        .map(|descriptor| descriptor.kind.id())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), descriptors.len());
    for descriptor in descriptors {
        assert_eq!(
            BuiltinJobDefinition::from_id(descriptor.kind.id()),
            Some(descriptor.kind)
        );
        assert!(descriptor.version > 0);
        assert!(!descriptor.name.is_empty());
    }
    #[cfg(feature = "job-bead")]
    assert_eq!(
        JobDefinitionDescriptor::for_kind(BuiltinJobDefinition::BeadLayerDistance).version,
        rozt_bead_job::DEFINITION_VERSION
    );
}

#[test]
fn compiled_in_artifact_uses_stable_build_identity_without_binary_io() {
    let first = compiled_in_server_artifact();
    let second = compiled_in_server_artifact();
    assert_eq!(first.kind, JobArtifactKind::CompiledIn);
    assert_eq!(first.identity, second.identity);
    assert_eq!(first.sha256, second.sha256);
    assert!(first.identity.starts_with("newvolim-server@"));
    assert_eq!(first.sha256.len(), 64);
}

#[tokio::test]
async fn dataset_writer_lease_excludes_readers_until_publication_finishes() {
    let leases = DatasetLeaseManager::default();
    let writer = vec![PinnedDatasetInput {
        dataset_id: DatasetId("cells".into()),
        expected_version: DatasetVersion(7).try_into().unwrap(),
        locator: PinnedDatasetLocator::default(),
        source_revision: "publication:7".into(),
        access: DatasetAccess::Write {
            namespaces: vec!["labels".into()],
        },
    }];
    let reader = vec![PinnedDatasetInput {
        dataset_id: DatasetId("cells".into()),
        expected_version: DatasetVersion(7).try_into().unwrap(),
        locator: PinnedDatasetLocator::default(),
        source_revision: "publication:7".into(),
        access: DatasetAccess::Read,
    }];
    let held = leases.acquire(&writer).await.unwrap();
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(20),
        leases.acquire(&reader)
    )
    .await
    .is_err());
    drop(held);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), leases.acquire(&reader))
            .await
            .unwrap()
            .is_ok()
    );
}

#[cfg(unix)]
fn bead_store_with_validator(
    root: &Path,
    enabled: bool,
    validator: DatasetVersionValidator,
) -> JobStore {
    bead_store_with_validator_and_output_roots(
        root,
        enabled,
        validator,
        vec![JobOutputRoot {
            id: "derived".into(),
            path: root.to_owned(),
            allow_symlinks: false,
        }],
    )
}

#[cfg(unix)]
fn bead_store_with_validator_and_output_roots(
    root: &Path,
    enabled: bool,
    validator: DatasetVersionValidator,
    output_roots: Vec<JobOutputRoot>,
) -> JobStore {
    let store = open_job_store(JobStoreConfig {
        root: root.join("jobs"),
        compute: JobComputeProfile {
            maximum_memory_per_node: 128 * 1024 * 1024,
            cpus_per_node: 2,
            gpus_per_node: 1,
            gpu_kind: Some("test-gpu".into()),
            wall_time_seconds: 3600,
            scratch_bytes: 0,
            local_concurrency: 1,
            local_total_memory: 128 * 1024 * 1024,
            local_gpu_capacity: 1,
            slurm: None,
        },
        models: SegmentationModels {
            sam_checkpoint: None,
            sam2_small_checkpoint: None,
            sam2_base_plus_checkpoint: None,
            sam2_large_checkpoint: None,
            sam1_checkpoint: None,
            cellpose: None,
            stardist: None,
        },
        workflows: WorkflowExecutables {
            registration: None,
            bead: enabled.then(|| PathBuf::from("/bin/sh")),
            search: enabled.then(|| PathBuf::from("/bin/sh")),
            runner: None,
        },
        output_roots,
    })
    .unwrap();
    crate::jobs::recovery::service::JobRecovery::recover(&store, validator, Vec::new()).unwrap();
    store
}

#[cfg(unix)]
fn bead_store(root: &Path, enabled: bool) -> JobStore {
    bead_store_with_validator(root, enabled, Arc::new(|_, _| Ok(())))
}

#[cfg(unix)]
#[test]
fn stale_output_reservations_are_reaped_and_corruption_is_quarantined() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let destination = root.path().join("derived.ome.zarr");
    let reservation_path =
        durable_reservation_path(&store.publication.output_reservation_root, &destination);
    write_json_atomic(
        &reservation_path,
        &DurableOutputReservation {
            job_id: "orphan".into(),
            destination,
            created_at_ms: 1,
        },
    )
    .unwrap();
    let corrupt = durable_reservation_path(
        &store.publication.output_reservation_root,
        &root.path().join("corrupt-output.ome.zarr"),
    );
    fs::write(&corrupt, b"not json").unwrap();

    assert_eq!(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .reap_stale_output_reservations()
            .unwrap(),
        1
    );
    assert!(!reservation_path.exists());
    assert!(!corrupt.exists());
    assert!(
        fs::read_dir(store.publication.output_reservation_root.join("quarantine"))
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".json.corrupt."))
    );
}

#[cfg(unix)]
#[test]
fn corrupt_clear_intent_is_quarantined_without_blocking_recovery() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let intents = store.root().join("clear-intents");
    fs::create_dir_all(&intents).unwrap();
    let corrupt = intents.join("broken.json");
    fs::write(&corrupt, b"not-json").unwrap();

    crate::jobs::recovery::service::JobRecovery::recover_clear_intents(&store).unwrap();

    assert!(!corrupt.exists());
    let quarantined = fs::read_dir(&intents)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect::<Vec<_>>();
    assert_eq!(quarantined.len(), 1);
    assert!(quarantined[0].starts_with("broken.json.corrupt."));
    crate::jobs::recovery::service::JobRecovery::recover_clear_intents(&store).unwrap();
    let after_second_recovery = fs::read_dir(&intents)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect::<Vec<_>>();
    assert_eq!(after_second_recovery, quarantined);
}

#[cfg(unix)]
#[test]
fn incomplete_batch_recovery_releases_its_durable_output_reservations() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let job_id = "planned-child".to_owned();
    let destination = root.path().join("planned-output.ome.zarr");
    let (reservation, _) = create_durable_reservation(
        &store.publication.output_reservation_root,
        &destination,
        &job_id,
    )
    .unwrap();
    let batch_id = "planned-batch";
    let directory = store.root().join("launch-batches");
    fs::create_dir_all(&directory).unwrap();
    write_json_atomic(
        &directory.join(format!("{batch_id}.json")),
        &serde_json::json!({
            "owner": "guest",
            "definitionId": BuiltinJobDefinition::BeadLayerDistance.id(),
            "definitionVersion": 1,
            "admission": "preparing",
            "cancellation": null,
            "result": JobBatchSubmissionResult {
                batch_id: JobBatchId(batch_id.into()),
                mode: JobBatchMode::MapEach,
                jobs: vec![JobBatchChild {
                    job_id: JobId(job_id),
                    input_dataset_id: None,
                }],
            }
        }),
    )
    .unwrap();

    crate::jobs::recovery::service::JobRecovery::recover_incomplete_batch_admissions(&store)
        .unwrap();

    assert!(!reservation.exists());
    assert!(!directory.join(format!("{batch_id}.json")).exists());
}

#[cfg(all(unix, feature = "job-bead"))]
#[test]
fn bead_definition_requires_configuration_and_captures_cpu_profile_and_executable() {
    let root = tempfile::tempdir().unwrap();
    let disabled = bead_store(root.path(), false);
    assert!(!disabled
        .definitions()
        .iter()
        .any(|d| d.id == BEAD_LAYER_DEFINITION));
    let enabled = bead_store(root.path(), true);
    let definition = enabled
        .definitions()
        .into_iter()
        .find(|d| d.id == BEAD_LAYER_DEFINITION)
        .unwrap();
    assert_eq!(definition.version, rozt_bead_job::DEFINITION_VERSION);
    assert_eq!(definition.profile.cpus_per_node, 2);
    assert_eq!(definition.profile.gpus_per_node, 0);
    assert_eq!(definition.profile.gpu_kind, None);
    assert!(definition.supports_pause);
    assert!(definition.payload_schema["properties"]
        .get("distanceCapUm")
        .is_some());
    let artifact = enabled
        .implementation_artifact_for_definition(JobDefinitionDescriptor::for_kind(
            BuiltinJobDefinition::BeadLayerDistance,
        ))
        .unwrap()
        .unwrap();
    assert_eq!(
        artifact.sha256,
        executable_artifact(&fs::canonicalize("/bin/sh").unwrap())
            .unwrap()
            .sha256
    );
}

#[cfg(unix)]
#[tokio::test]
async fn submission_requires_a_pinned_input_before_starting_a_job() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let request = JobSubmission {
        definition_id: BuiltinJobDefinition::InspectDataset.id().into(),
        input_dataset: "source".into(),
        input_dataset_version: None,
        payload: json!({}),
        output: JobOutputTarget::default(),
    };
    let error = crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .submit(
            request,
            root.path().join("source.ome.zarr"),
            root.path().join("source.ome.zarr"),
            vec![],
            vec![],
            None,
            "test".into(),
            None,
        )
        .unwrap_err();
    assert!(error.contains("pinned input dataset version"), "{error}");
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .list()
            .unwrap()
            .is_empty()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn multi_input_job_does_not_start_when_any_pinned_version_mismatches() {
    let root = tempfile::tempdir().unwrap();
    let validated = Arc::new(Mutex::new(Vec::<DatasetId>::new()));
    let seen = validated.clone();
    let store = bead_store_with_validator(
        root.path(),
        false,
        Arc::new(move |dataset, _| {
            seen.lock().unwrap().push(dataset.clone());
            if dataset.0 == "stale" {
                Err("publication changed".into())
            } else {
                Ok(())
            }
        }),
    );
    let primary = root.path().join("primary.ome.zarr");
    let stale = root.path().join("stale.ome.zarr");
    fs::create_dir_all(&primary).unwrap();
    fs::create_dir_all(&stale).unwrap();
    let summary =
        crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
            .submit_deferred(
                JobSubmission {
                    definition_id: BuiltinJobDefinition::InspectDataset.id().into(),
                    input_dataset: DatasetId("primary".into()),
                    input_dataset_version: Some(DatasetVersion(7)),
                    payload: json!({}),
                    output: JobOutputTarget::default(),
                },
                primary.clone(),
                primary,
                vec![stale],
                vec![PinnedDatasetInput {
                    dataset_id: DatasetId("stale".into()),
                    expected_version: DatasetVersion(8).try_into().unwrap(),
                    locator: PinnedDatasetLocator::default(),
                    source_revision: String::new(),
                    access: DatasetAccess::Read,
                }],
                None,
                "test".into(),
                None,
            )
            .unwrap();
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .launch_deferred(&summary.id)
        .unwrap();

    let failed = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let detail =
                crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
                    .detail(&summary.id)
                    .unwrap();
            if detail.summary.state == JobLifecycleState::Failed {
                break detail;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    assert!(failed.summary.progress.message.contains("stale"));
    assert_eq!(
        *validated.lock().unwrap(),
        vec![DatasetId("primary".into()), DatasetId("stale".into())]
    );
    let directory = store.root().join(&summary.id);
    assert!(!directory.join("launch/backend.json").exists());
    assert!(!directory.join("result.json").exists());
}

#[cfg(unix)]
#[test]
fn launch_drafts_are_durable_revisioned_and_principal_scoped() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let compatibility = JobCompatibilityResult {
        definition_id: "dataset.build-pyramid".into(),
        definition_version: newvolim_protocol::JobDefinitionVersion(1),
        compatible: true,
        datasets: Vec::new(),
        group_issues: Vec::new(),
        compatibility_token: "test-token".into(),
    };
    let created = crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
        .create_launch_draft(
            "alice",
            CreateJobLaunchDraftRequest {
                definition_id: "dataset.build-pyramid".into(),
                definition_version: newvolim_protocol::JobDefinitionVersion(1),
                inputs: newvolim_protocol::JobInputSelection::None,
                source: newvolim_protocol::JobLaunchSource::CatalogSelection,
                payload: json!({}),
                output: None,
            },
            compatibility.clone(),
        )
        .unwrap();
    assert_eq!(created.revision, 1);
    assert!(
        crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
            .launch_draft("bob", &created.id.0)
            .is_err()
    );
    assert!(
        crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
            .patch_launch_draft(
                "alice",
                &created.id.0,
                PatchJobLaunchDraftRequest {
                    expected_revision: 0,
                    inputs: None,
                    payload: None,
                    output: None,
                },
                compatibility.clone(),
            )
            .unwrap_err()
            .contains("revision changed")
    );
    let patched = crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
        .patch_launch_draft(
            "alice",
            &created.id.0,
            PatchJobLaunchDraftRequest {
                expected_revision: 1,
                inputs: None,
                payload: Some(json!({"levels": 3})),
                output: None,
            },
            compatibility,
        )
        .unwrap();
    assert_eq!(patched.revision, 2);
    drop(store);
    let reopened = bead_store(root.path(), false);
    assert_eq!(
        crate::jobs::application::batch_store::JobBatchStore::from_store(&reopened)
            .launch_draft("alice", &created.id.0)
            .unwrap()
            .payload["levels"],
        3
    );
}

#[test]
fn bead_payload_validation_preserves_defaults_and_rejects_invalid_or_unknown_fields() {
    let bead = JobDefinitionDescriptor::for_kind(BuiltinJobDefinition::BeadLayerDistance);
    let value = DEFINITION_REGISTRY
        .validate_payload(
            bead.kind.id(),
            JobDefinitionVersion(bead.version),
            json!({}),
        )
        .unwrap();
    assert_eq!(value["distanceCapUm"], 600.0);
    assert_eq!(value["stainedEpithelium"], false);
    for value in [
        json!({"distanceCapUm":0}),
        json!({"zarr":"/source"}),
        json!({"maxSamples":0}),
    ] {
        assert!(DEFINITION_REGISTRY
            .validate_payload(bead.kind.id(), JobDefinitionVersion(bead.version), value,)
            .is_err());
    }
}

#[test]
fn bead_overlay_links_source_without_copying_or_changing_it() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.ome.zarr");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("zarr.json"), "source metadata").unwrap();
    let stage = root.path().join("stage.ome.zarr");
    fs::create_dir(&stage).unwrap();
    write_json_atomic(
        &stage.join(OUTPUT_OWNER_FILE),
        &json!({"schema":"rozt.job-output-owner/v1","jobId":"bead-job"}),
    )
    .unwrap();
    assert!(prepare_bead_overlay(&stage, &source, "other-job", "source", 2).is_err());
    prepare_bead_overlay(&stage, &source, "bead-job", "source", 2).unwrap();
    let metadata: Value = read_json(&stage.join("zarr.json")).unwrap();
    assert_eq!(metadata["attributes"]["overlay"]["source"], json!(source));
    assert_eq!(
        metadata["attributes"]["rozt"]["derivedOutput"]["definitionVersion"],
        2
    );
    assert_eq!(
        fs::read_to_string(source.join("zarr.json")).unwrap(),
        "source metadata"
    );
    // Each durable JSON document owns a stable sidecar lock inode. Keeping the inode avoids
    // the split-lock race where another process still holds the unlinked lock while a third
    // writer creates and locks a replacement.
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 4);
}

#[test]
fn cancelled_table_replacement_removes_attempt_and_restores_previous_table() {
    let root = tempfile::tempdir().unwrap();
    let tables = root.path().join("tables");
    let destination = tables.join("measurements");
    let backup = tables.join(".measurements.rozt-job-7.backup");
    fs::create_dir_all(&destination).unwrap();
    fs::write(
        destination.join(".rozt-job-owner.json"),
        br#"{"jobId":"job-7"}"#,
    )
    .unwrap();
    fs::write(destination.join("new"), b"attempt").unwrap();
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("old"), b"previous").unwrap();

    let removed = cleanup_sam_object_table_attempt(root.path(), "measurements", "job-7").unwrap();
    assert_eq!(removed, ["measurements"]);
    assert_eq!(fs::read(destination.join("old")).unwrap(), b"previous");
    assert!(!destination.join(".rozt-job-owner.json").exists());
    assert!(!backup.exists());
}

#[test]
fn separate_output_publication_and_cancellation_restore_replaced_dataset() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.ome.zarr");
    let destination = root.path().join("result.ome.zarr");
    let staging = root.path().join(".result.ome.zarr.rozt-job-9.partial");
    let backup = root.path().join(".result.ome.zarr.rozt-job-9.backup");
    fs::create_dir_all(source.join("0/c/0/0")).unwrap();
    fs::write(source.join("zarr.json"), br#"{"node_type":"group"}"#).unwrap();
    fs::write(source.join("0/c/0/0/0"), b"pixels").unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(destination.join("old"), b"previous").unwrap();

    clone_dataset_for_output(&source, &staging, "job-9", || false).unwrap();
    let output = ResolvedSeparateOutput {
        configured_root_id: "derived".into(),
        staging_root: staging,
        destination_root: destination.clone(),
        backup_root: backup.clone(),
        dataset_name: "result".into(),
        conflict_policy: JobOutputConflictPolicy::Replace,
    };
    let capability = JobOutputRoot {
        id: "derived".into(),
        path: root.path().to_owned(),
        allow_symlinks: false,
    };
    publish_separate_output(&capability, &output, "job-9").unwrap();
    assert_eq!(fs::read(destination.join("0/c/0/0/0")).unwrap(), b"pixels");
    assert!(backup.join("old").is_file());

    cleanup_separate_output(&capability, &output, "job-9").unwrap();
    assert_eq!(fs::read(destination.join("old")).unwrap(), b"previous");
    assert!(!backup.exists());
}

#[test]
fn publication_intent_is_durable_before_catalog_acknowledgement() {
    let root = tempfile::tempdir().unwrap();
    let id = "publication-job";
    let expected = DatasetPublication {
        publication_id: id.into(),
        job_id: id.into(),
        dataset_name: "result".into(),
        root: root.path().join("result.ome.zarr"),
        conflict_policy: JobOutputConflictPolicy::Fail,
        phase: DatasetPublicationPhase::Installed,
    };
    let path = root.path().join("publication.json");
    write_json_atomic(&path, &expected).unwrap();
    let recovered: DatasetPublication = read_json(&path).unwrap();
    assert_eq!(recovered.publication_id, expected.publication_id);
    assert_eq!(recovered.job_id, id);
    assert_eq!(recovered.dataset_name, "result");
    assert_eq!(recovered.root, expected.root);
}

fn conversion_request(output_name: &str) -> JobSubmission {
    JobSubmission {
        definition_id: CONVERT_OMEZARR_DEFINITION.into(),
        input_dataset: DatasetId("upload-fixture".into()),
        input_dataset_version: None,
        payload: json!({"uploadId":"fixture", "inputFile":"image.tif"}),
        output: JobOutputTarget::SeparateDataset {
            configured_root_id: "derived".into(),
            relative_name: output_name.into(),
            conflict_policy: JobOutputConflictPolicy::Fail,
        },
    }
}

#[test]
fn failed_batch_reservation_creates_no_children_and_leaves_no_reservations() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let children = vec![
        (
            "batch-child-a".into(),
            conversion_request("same.ome.zarr"),
            root.path().join("upload-a"),
        ),
        (
            "batch-child-b".into(),
            conversion_request("same.ome.zarr"),
            root.path().join("upload-b"),
        ),
    ];

    let error = crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
        .reserve_batch_outputs(&children)
        .unwrap_err();
    assert!(error.contains("same output destination"), "{error}");
    assert!(store
        .publication
        .output_reservations
        .lock()
        .unwrap()
        .is_empty());
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .list()
            .unwrap()
            .is_empty()
    );
    assert!(!store.root().join("batch-child-a").exists());
    assert!(!store.root().join("batch-child-b").exists());
}

#[test]
fn incomplete_batch_journal_rolls_back_every_predeclared_child() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let admission = crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
        .begin_batch_admission(
            "owner",
            CONVERT_OMEZARR_DEFINITION,
            1,
            JobBatchMode::MapEach,
            vec![
                ("batch-child-a".into(), Some("a".into())),
                ("batch-child-b".into(), Some("b".into())),
            ],
        )
        .unwrap();
    for child in &admission.jobs {
        fs::create_dir_all(store.root().join(&child.job_id.0)).unwrap();
    }

    crate::jobs::recovery::service::JobRecovery::recover_incomplete_batch_admissions(&store)
        .unwrap();

    for child in &admission.jobs {
        assert!(!store.root().join(&child.job_id.0).exists());
    }
    assert!(!store
        .root()
        .join("launch-batches")
        .join(format!("{}.json", admission.batch_id.0))
        .exists());
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .list()
            .unwrap()
            .is_empty()
    );
    assert!(store
        .publication
        .output_reservations
        .lock()
        .unwrap()
        .is_empty());
}

#[test]
fn batch_admission_requires_every_durable_checkpoint_in_order() {
    use crate::jobs::repository::records::BatchAdmissionState;

    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let batches = crate::jobs::application::batch_store::JobBatchStore::from_store(&store);
    let admission = batches
        .begin_batch_admission(
            "owner",
            CONVERT_OMEZARR_DEFINITION,
            1,
            JobBatchMode::MapEach,
            vec![("batch-child".into(), Some("image".into()))],
        )
        .unwrap();
    let id = &admission.batch_id.0;
    assert_eq!(
        store.repository.read_batch(id).unwrap().admission,
        BatchAdmissionState::Planned
    );
    assert!(batches.commit_batch_admission("owner", id).is_err());

    batches.mark_batch_outputs_reserved("owner", id).unwrap();
    assert_eq!(
        store.repository.read_batch(id).unwrap().admission,
        BatchAdmissionState::Reserved
    );
    assert!(batches.commit_batch_admission("owner", id).is_err());

    batches.mark_batch_children_admitted("owner", id).unwrap();
    assert_eq!(
        store.repository.read_batch(id).unwrap().admission,
        BatchAdmissionState::Admitted
    );
    batches.commit_batch_admission("owner", id).unwrap();
    assert_eq!(
        store.repository.read_batch(id).unwrap().admission,
        BatchAdmissionState::Committed
    );
    assert!(
        crate::jobs::recovery::service::JobRecovery::rollback_batch_admission(&store, id).is_err()
    );
}

#[test]
fn partial_batch_admission_rollback_clears_every_child_authority() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let ids = vec!["partial-child-a".to_owned(), "partial-child-b".to_owned()];
    let batches = crate::jobs::application::batch_store::JobBatchStore::from_store(&store);
    let admission = batches
        .begin_batch_admission(
            "owner",
            CONVERT_OMEZARR_DEFINITION,
            1,
            JobBatchMode::MapEach,
            vec![(ids[0].clone(), None), (ids[1].clone(), None)],
        )
        .unwrap();
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .claim_batch_capacity("owner", &ids)
        .unwrap();

    let upload_a = root.path().join("upload-a/data");
    let upload_b = root.path().join("upload-b/data");
    for (upload, upload_id) in [(&upload_a, "upload-a"), (&upload_b, "upload-b")] {
        fs::create_dir_all(upload).unwrap();
        write_json_atomic(
            &upload.parent().unwrap().join("manifest.json"),
            &json!({"id":upload_id, "complete":true}),
        )
        .unwrap();
    }
    let request_a = conversion_request("partial-a.ome.zarr");
    let request_b = conversion_request("partial-b.ome.zarr");
    crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
        .reserve_batch_outputs(&[
            (ids[0].clone(), request_a.clone(), upload_a.clone()),
            (ids[1].clone(), request_b, upload_b),
        ])
        .unwrap();
    batches
        .mark_batch_outputs_reserved("owner", &admission.batch_id.0)
        .unwrap();

    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .submit_deferred_for_batch(
            request_a,
            upload_a.clone(),
            upload_a,
            Vec::new(),
            Vec::new(),
            None,
            "owner".into(),
            None,
            ids[0].clone(),
        )
        .unwrap();
    assert!(store.root().join(&ids[0]).is_dir());
    assert_eq!(
        store
            .admission_resources
            .batch_capacity_claims
            .lock()
            .unwrap()
            .len(),
        1
    );

    crate::jobs::recovery::service::JobRecovery::rollback_batch_admission(
        &store,
        &admission.batch_id.0,
    )
    .unwrap();

    assert!(ids.iter().all(|id| !store.root().join(id).exists()));
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .list()
            .unwrap()
            .is_empty()
    );
    assert!(store
        .publication
        .output_reservations
        .lock()
        .unwrap()
        .is_empty());
    assert!(store
        .admission_resources
        .batch_capacity_claims
        .lock()
        .unwrap()
        .is_empty());
    assert!(!store
        .root()
        .join("launch-batches")
        .join(format!("{}.json", admission.batch_id.0))
        .exists());
}

#[test]
fn batch_cancellation_checkpoints_each_dispatched_child() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let batch = crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
        .save_batch(
            "owner",
            CONVERT_OMEZARR_DEFINITION,
            1,
            JobBatchMode::MapEach,
            vec![("child-a".into(), None), ("child-b".into(), None)],
        )
        .unwrap();

    assert_eq!(
        crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
            .prepare_batch_cancellation("owner", &batch.batch_id.0)
            .unwrap(),
        vec!["child-a".to_owned(), "child-b".to_owned()]
    );
    crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
        .record_batch_cancellation_dispatched(&batch.batch_id.0, "child-a")
        .unwrap();
    assert_eq!(
        crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
            .batch_cancellation_remaining(&batch.batch_id.0)
            .unwrap()
            .unwrap(),
        vec!["child-b".to_owned()]
    );
    crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
        .record_batch_cancellation_dispatched(&batch.batch_id.0, "child-b")
        .unwrap();
    assert!(
        crate::jobs::application::batch_store::JobBatchStore::from_store(&store)
            .batch_cancellation_remaining(&batch.batch_id.0)
            .unwrap()
            .is_none()
    );
}

#[test]
fn separate_output_cannot_succeed_until_publication_is_acknowledged() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let job_id = "publication-gated-job";
    let upload_root = root.path().join("upload").join("data");
    fs::create_dir_all(&upload_root).unwrap();
    write_json_atomic(
        &upload_root.parent().unwrap().join("manifest.json"),
        &json!({"id":"upload", "complete":true}),
    )
    .unwrap();
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .claim_batch_capacity("owner", &[job_id.to_owned()])
        .unwrap();
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .submit_deferred_for_batch(
            conversion_request("published.ome.zarr"),
            upload_root.clone(),
            upload_root,
            Vec::new(),
            Vec::new(),
            None,
            "owner".into(),
            None,
            job_id.into(),
        )
        .unwrap();
    store
        .update(job_id, JobEvent::Start, "starting", 0, 1, "Starting")
        .unwrap();
    store
        .update(
            job_id,
            JobEvent::ExecutionStarted,
            "running",
            0,
            1,
            "Running",
        )
        .unwrap();
    let resolved: ResolvedJobInput =
        read_json(&store.root().join(job_id).join("launch/input.json")).unwrap();
    let output = resolved.separate_output.unwrap();
    fs::create_dir_all(&output.staging_root).unwrap();
    write_json_atomic(
        &output.staging_root.join(OUTPUT_OWNER_FILE),
        &json!({"schema":"rozt.job-output-owner/v1", "jobId":job_id}),
    )
    .unwrap();
    write_json_atomic(
        &store.root().join(job_id).join("result.json"),
        &json!({"seriesWritten":[0], "inputFile":"image.tif"}),
    )
    .unwrap();

    crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
        .finish_succeeded_from_result(job_id)
        .unwrap();

    let publishing =
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .detail(job_id)
            .unwrap()
            .summary;
    assert_eq!(publishing.state, JobLifecycleState::Running);
    assert_eq!(publishing.progress.phase, "publishing");
    assert!(publishing.finished_at_ms.is_none());
    assert!(store.root().join(job_id).join("publication.json").is_file());
    let publication: DatasetPublication =
        read_json(&store.root().join(job_id).join("publication.json")).unwrap();
    assert_eq!(publication.phase, DatasetPublicationPhase::Ready);
    assert_eq!(
        store.publication.output_reservations.lock().unwrap().len(),
        1
    );

    crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
        .publication_coordinator()
        .acknowledge(job_id)
        .unwrap();

    let published =
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .detail(job_id)
            .unwrap()
            .summary;
    assert_eq!(published.state, JobLifecycleState::Succeeded);
    assert_eq!(published.progress.phase, "complete");
    assert!(published.finished_at_ms.is_some());
    assert!(!store.root().join(job_id).join("publication.json").exists());
    assert!(store
        .publication
        .output_reservations
        .lock()
        .unwrap()
        .is_empty());
}

#[cfg(unix)]
#[test]
fn rolled_back_installed_publication_does_not_resurrect_during_recovery() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let job_id = "rolled-back-publication";
    let upload_root = root.path().join("upload").join("data");
    fs::create_dir_all(&upload_root).unwrap();
    write_json_atomic(
        &upload_root.parent().unwrap().join("manifest.json"),
        &json!({"id":"upload", "complete":true}),
    )
    .unwrap();
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .claim_batch_capacity("owner", &[job_id.to_owned()])
        .unwrap();
    crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
        .submit_deferred_for_batch(
            conversion_request("rolled-back.ome.zarr"),
            upload_root.clone(),
            upload_root,
            Vec::new(),
            Vec::new(),
            None,
            "owner".into(),
            None,
            job_id.into(),
        )
        .unwrap();
    let resolved: ResolvedJobInput =
        read_json(&store.root().join(job_id).join("launch/input.json")).unwrap();
    let output = resolved.separate_output.unwrap();
    fs::create_dir_all(&output.staging_root).unwrap();
    write_json_atomic(
        &output.staging_root.join(OUTPUT_OWNER_FILE),
        &json!({"schema":"rozt.job-output-owner/v1", "jobId":job_id}),
    )
    .unwrap();
    write_json_atomic(
        &store.root().join(job_id).join("result.json"),
        &json!({"seriesWritten":[0]}),
    )
    .unwrap();

    let prepared = store.persist_publication_intent(job_id, &output).unwrap();
    publish_separate_output(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .output_root_for(&output)
            .unwrap(),
        &output,
        job_id,
    )
    .unwrap();
    let installed = store.mark_publication_installed(job_id, prepared).unwrap();
    crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
        .rollback_installed_publication(job_id, &output)
        .unwrap();
    fs::remove_file(store.root().join(job_id).join("result.json")).unwrap();

    assert!(!output.destination_root.exists());
    assert!(!store.root().join(job_id).join("publication.json").exists());
    // Simulate the stale Installed record written by an older server after it had already
    // cleaned the destination and result. Recovery must retire it locally, not abort startup or
    // publish a phantom dataset.
    write_json_atomic(
        &store.root().join(job_id).join("publication.json"),
        &installed,
    )
    .unwrap();
    drop(store);
    let reopened = bead_store(root.path(), false);
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(reopened.clone())
            .detail(job_id)
            .is_ok()
    );
    assert!(!reopened
        .root()
        .join(job_id)
        .join("publication.json")
        .exists());
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(reopened.clone())
            .publication_coordinator()
            .pending()
            .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn publication_recovery_isolates_corruption_and_removed_output_configuration() {
    let root = tempfile::tempdir().unwrap();
    let store = bead_store(root.path(), false);
    let upload_root = root.path().join("upload-isolation").join("data");
    fs::create_dir_all(&upload_root).unwrap();
    write_json_atomic(
        &upload_root.parent().unwrap().join("manifest.json"),
        &json!({"id":"upload-isolation", "complete":true}),
    )
    .unwrap();
    let submit = |id: &str, name: &str| {
        crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
            .claim_batch_capacity("owner", &[id.to_owned()])
            .unwrap();
        crate::jobs::admission::scheduler::JobAdmissionScheduler::from_store(store.clone())
            .submit_deferred_for_batch(
                conversion_request(name),
                upload_root.clone(),
                upload_root.clone(),
                Vec::new(),
                Vec::new(),
                None,
                "owner".into(),
                None,
                id.into(),
            )
            .unwrap();
    };
    submit("missing-output-config", "missing-config.ome.zarr");
    submit("corrupt-publication", "corrupt.ome.zarr");
    submit("healthy-recovery", "healthy.ome.zarr");

    let bad_id = "missing-output-config";
    let input_path = store.root().join(bad_id).join("launch/input.json");
    let resolved: ResolvedJobInput = read_json(&input_path).unwrap();
    let output = resolved.separate_output.as_ref().unwrap().clone();
    fs::create_dir_all(&output.staging_root).unwrap();
    write_json_atomic(
        &output.staging_root.join(OUTPUT_OWNER_FILE),
        &json!({"schema":"rozt.job-output-owner/v1", "jobId":bad_id}),
    )
    .unwrap();
    write_json_atomic(
        &store.root().join(bad_id).join("result.json"),
        &json!({"seriesWritten":[0]}),
    )
    .unwrap();
    let prepared = store.persist_publication_intent(bad_id, &output).unwrap();
    publish_separate_output(
        crate::jobs::application::store_service::JobApplicationStore::new(store.clone())
            .output_root_for(&output)
            .unwrap(),
        &output,
        bad_id,
    )
    .unwrap();
    store.mark_publication_installed(bad_id, prepared).unwrap();
    assert!(store.root().join(bad_id).join("publication.json").is_file());
    assert_eq!(
        read_json::<DatasetPublication>(&store.root().join(bad_id).join("publication.json"))
            .unwrap()
            .phase,
        DatasetPublicationPhase::Installed
    );
    fs::remove_file(input_path).unwrap();

    fs::write(
        store
            .root()
            .join("corrupt-publication")
            .join("publication.json"),
        b"{not-json",
    )
    .unwrap();
    // Keep recovery deterministic and transport-free: none of these fixtures should launch a
    // worker. The two damaged terminal projections must be quarantined while the healthy one is
    // retained, proving that one job cannot abort or poison recovery of its siblings.
    for id in [bad_id, "corrupt-publication", "healthy-recovery"] {
        let status_path = store.root().join(id).join("status.json");
        let mut summary: JobSummary = read_json(&status_path).unwrap();
        summary.state = JobLifecycleState::Succeeded;
        summary.finished_at_ms = Some(now_ms());
        write_json_atomic(&status_path, &summary).unwrap();
    }
    drop(store);

    let reopened = bead_store_with_validator_and_output_roots(
        root.path(),
        false,
        Arc::new(|_, _| Ok(())),
        Vec::new(),
    );
    assert_eq!(
        crate::jobs::application::store_service::JobApplicationStore::new(reopened.clone())
            .detail(bad_id)
            .unwrap()
            .summary
            .state,
        JobLifecycleState::Lost
    );
    assert_eq!(
        crate::jobs::application::store_service::JobApplicationStore::new(reopened.clone())
            .detail("corrupt-publication")
            .unwrap()
            .summary
            .state,
        JobLifecycleState::Lost
    );
    assert!(
        crate::jobs::application::store_service::JobApplicationStore::new(reopened.clone())
            .detail("healthy-recovery")
            .is_ok()
    );
    assert_eq!(
        crate::jobs::application::store_service::JobApplicationStore::new(reopened.clone())
            .detail("healthy-recovery")
            .unwrap()
            .summary
            .state,
        JobLifecycleState::Succeeded
    );
}

#[cfg(unix)]
#[test]
fn output_descendants_reject_symlinks_unless_operator_opts_in() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), root.path().join("linked")).unwrap();
    let parent = root.path().join("linked/results");
    let destination = parent.join("image.ome.zarr");
    let staging = parent.join(".image.ome.zarr.partial");
    let backup = parent.join(".image.ome.zarr.backup");
    let restricted = JobOutputRoot {
        id: "derived".into(),
        path: root.path().to_owned(),
        allow_symlinks: false,
    };
    assert!(validate_output_paths(
        &restricted,
        &parent,
        [&destination, &staging, &backup],
        true,
    )
    .unwrap_err()
    .contains("symbolic link"));
    assert!(!outside.path().join("results").exists());

    let permissive = JobOutputRoot {
        allow_symlinks: true,
        ..restricted
    };
    validate_output_paths(
        &permissive,
        &parent,
        [&destination, &staging, &backup],
        true,
    )
    .unwrap();
    assert!(outside.path().join("results").is_dir());
}

#[test]
fn reviewed_sam_pair_publishes_together_and_refreshes_registry() {
    let root = tempfile::tempdir().unwrap();
    let labels = root.path().join("labels");
    let tables = root.path().join("tables");
    let label_staging = labels.join(".reviewed.rozt-1-0.partial");
    let table_staging = tables.join(".reviewed.rozt-job-11.partial");
    let lock = labels.join(".reviewed.rozt.lock");
    fs::create_dir_all(&label_staging).unwrap();
    fs::create_dir_all(&table_staging).unwrap();
    fs::write(
        label_staging.join(".rozt-job-owner.json"),
        br#"{"jobId":"job-11"}"#,
    )
    .unwrap();
    fs::write(
        table_staging.join(".rozt-job-owner.json"),
        br#"{"jobId":"job-11"}"#,
    )
    .unwrap();
    fs::write(&lock, br#"{"jobId":"job-11"}"#).unwrap();
    fs::write(
            label_staging.join("zarr.json"),
            br#"{"zarr_format":3,"node_type":"group","attributes":{"image-label":{},"ome":{"version":"0.5","multiscales":[]}}}"#,
        )
        .unwrap();
    let review = SamJobReview {
        schema_version: SAM_REVIEW_SCHEMA_VERSION,
        job_id: "job-11".into(),
        result_name: "reviewed".into(),
        label_staging: label_staging.clone(),
        label_destination: labels.join("reviewed"),
        label_lock: lock.clone(),
        table_staging: table_staging.clone(),
        table_destination: tables.join("reviewed"),
        object_count: 1,
    };

    publish_sam_review(&review, root.path(), "job-11").unwrap();

    assert!(labels.join("reviewed").is_dir());
    assert!(tables.join("reviewed").is_dir());
    assert!(!label_staging.exists());
    assert!(!table_staging.exists());
    assert!(!lock.exists());
    let registry: Value = read_json(&labels.join("zarr.json")).unwrap();
    assert_eq!(
        registry.pointer("/attributes/ome/labels/0"),
        Some(&json!("reviewed"))
    );
}

#[test]
fn legacy_result_and_execution_files_decode_at_the_persistence_boundary() {
    let result = decode_legacy_result(
        LegacyDefinitionAuthority::new(&DEFINITION_REGISTRY),
        BuiltinJobDefinition::InspectDataset.id(),
        json!({"files":3,"bytes":17,"provenance":{"old":true}}),
    )
    .unwrap();
    assert_eq!(
        result,
        JobResultDocument::DatasetInspection {
            files: 3,
            bytes: 17
        }
    );
    let plugin_event = decode_legacy_execution_event(
        json!({"schema":"plugin.progress/v3","type":"custom","score":0.8}),
        Some("plugin.example"),
    );
    assert!(matches!(
        plugin_event,
        JobExecutionEvent::ExternalPlugin { opaque }
            if opaque.schema == "plugin.progress/v3"
                && opaque.payload.get("score").and_then(Value::as_f64) == Some(0.8)
    ));
}

#[test]
fn upload_lease_waiter_cannot_recreate_a_retired_session() {
    let root = tempfile::tempdir().unwrap();
    let session = root.path().join("upload-1");
    let data = session.join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(
        session.join("manifest.json"),
        br#"{"id":"upload-1","complete":true}"#,
    )
    .unwrap();
    let lock_path = session.join("manifest.lock");
    let deletion_lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    deletion_lock.lock_exclusive().unwrap();

    let waiting_data = data.clone();
    let waiter = std::thread::spawn(move || acquire_upload_lease(&waiting_data, "job-1"));
    std::thread::sleep(std::time::Duration::from_millis(50));
    let retired = root.path().join("retired");
    fs::rename(&session, &retired).unwrap();
    FileExt::unlock(&deletion_lock).unwrap();

    assert!(waiter.join().unwrap().is_err());
    assert!(
        !session.exists(),
        "lease admission recreated the retired path"
    );
}
