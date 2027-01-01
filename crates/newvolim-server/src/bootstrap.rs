use crate::catalog::identity_index::CatalogIdentityIndex;
use crate::catalog::index::CatalogIndex;
use crate::catalog::lifecycle::context::CatalogContext;
use crate::catalog::lifecycle::scan::mark_catalog_scan_failed;
use crate::clock::unix_now_ms;
use crate::http::contract::ContractRouterExt;
use crate::search_status::routes::{
    answer_search_status_question, get_search_status_events, get_search_status_questions,
    get_search_status_snapshot, list_search_status_sources, register_search_status_source,
    withdraw_search_status_decision,
};
use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::{self, owner::AnnotationStore},
    app_state::{AppState, CatalogRouteState},
    auth_store::AuthStore,
    batch_backend::SlurmBackendConfig,
    catalog::{
        command_adapter::CatalogCommandAdapter,
        config::{CatalogSourceConfig, RegistryConfig},
        coordinator::CatalogScanCoordinator,
        directories::{create_catalog_directory, list_catalog_directories},
        discovery::{
            dataset_list_entries, hydrate_dataset_metadata, parse_catalog_sources,
            parse_dataset_registry, parse_job_output_roots, unique_catalog_source_id,
            with_overlay_entries,
        },
        lifecycle::snapshot::restore_persisted_catalog,
        model::LiveCatalogSnapshot,
        move_transaction::move_catalog_datasets,
        routes::{
            catalog_publisher, catalog_scan_status, get_plate, invalidate_dataset, list_datasets,
            list_plates, refresh_collection_metadata, refresh_dataset_metadata_catalog,
            rescan_collections, rescan_datasets, resolve_dataset_catalog,
        },
        service::CatalogQuery,
        storage::PersistedCatalogSnapshot,
    },
    cli::{Args, AuthMode, Command, GuestCommand, JobBackendChoice, UserCommand},
    collections::routes::{
        get_collection, get_collection_embedding, get_collection_object_crop, list_collections,
        lookup_collection_objects, query_collection_embedding, query_collection_embedding_columnar,
        query_collection_histogram,
    },
    collections::store::CollectionCatalog,
    dataset::{
        annotations::routes::{
            add_annotation, annotation_layer, annotation_layers, annotation_projection, annotation_handles_project,
            annotation_roi_tables, clear_physical_objects, group_physical_objects, create_annotation_layer,
            delete_annotation, delete_annotation_layer, detach_annotation, edit_physical_object,
            export_annotation_geojson, import_annotation_geojson, import_annotation_roi,
            scene_objects_surface_pick, import_physical_objects, instance_annotation_layers, instance_annotation_owners,
            landmark_surface_pick, patch_annotation_properties, physical_objects,
            remove_physical_object, renest_annotation_layer, replace_annotation_state,
            save_annotation_layer, save_annotation_roi, save_annotation_to, scene_objects_pick,
            set_annotation_visibility, update_annotation,
        },
        gating::{
            dataset_object_export, dataset_object_gate_evaluate, dataset_object_gate_plot,
            dataset_region_counts, dataset_segmentation_trash,
            mutate_dataset_object_review_from_gate, restore_dataset_segmentation,
            trash_dataset_segmentation,
        },
        image_group::routes::{
            add_dataset_layer, dataset_image_group, dataset_instance_overlays,
            dataset_object_markers, move_dataset_layer, remove_dataset_layer,
            restore_image_comparison, set_dataset_channel, set_dataset_image_display_state,
            set_dataset_layer_placement, set_dataset_layer_transform, set_dataset_layer_visibility,
            set_dataset_layer_deformation, reload_dataset_layer_deformation,
            dataset_layer_deformations,
        },
        imaging::{dataset_plane_profile, dataset_spectrum, dataset_thumbnail, read_zarr_asset},
        labels::{
            dataset_feature_presence, dataset_features, dataset_label_plane_ids,
            dataset_label_value, dataset_objects,
        },
        metadata::routes::{
            dataset_channels, dataset_image_descriptor, dataset_image_metadata,
            patch_dataset_metadata, replace_dataset_image_metadata,
        },
        proofreading::routes::{
            create_dataset_label, dataset_label_review, dataset_label_review_item,
            dataset_object_categories, dataset_object_item, dataset_object_review, dataset_object_row, dataset_segment_info,
            dataset_segment_map, detach_dataset_fragment, merge_dataset_segments,
            mutate_dataset_label_review, mutate_dataset_object_review, paint_dataset_label,
            paint_dataset_surface_label, redo_dataset_segment_map, split_dataset_segment,
            undo_dataset_segment_map,
        },
        scene::routes::{
            browser_scene_chunks, browser_scene_plan, browser_source_chunks,
            browser_source_content_chunks, browser_source_plan, dataset_settings,
            retire_source_stream, set_dataset_settings,
        },
        tracking::{
            dataset_lineage_annotations, dataset_tracking_band, dataset_tracking_lineage,
            dataset_tracking_overview, dataset_tracking_resolve, dataset_tracking_series,
            dataset_tracking_series_batch, dataset_tracking_track, dataset_tracking_trails,
            mutate_dataset_lineage_annotations, mutate_dataset_tracking,
        },
    },
    dataset_version_store::DatasetVersionStore,
    features::store::FeatureStore,
    http::health::health,
    jobs::{
        repository::domain::ModelJobConfig,
        routes::{
            admission::submit_job,
            batch::{cancel_job_batch, job_batch_summary, submit_job_batch},
            compatibility::{
                compatible_job_definitions, job_definition_compatibility, job_definitions,
            },
            drafts::{
                create_job_launch_draft, delete_job_launch_draft, get_job_launch_draft,
                patch_job_launch_draft,
            },
            monitoring::{
                job_output_roots, job_projection, job_projection_notifications, list_jobs,
            },
            operations::{
                approve_job_review, cancel_job, clear_completed_jobs, clear_job, job_label_preview,
                job_label_preview_plane_tile, job_label_preview_tile, pause_job, reject_job_review,
                resume_job, retry_job, retry_job_cleanup,
            },
            status::{job_artifact, job_detail, job_events, job_progress, job_stderr, job_stdout},
            uploads::{append_upload, complete_upload, create_upload, delete_upload, get_upload},
        },
    },
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    plates::model::PlateCatalog,
    render::{
        dispatcher::service::render_dispatcher,
        native::service::PalaceNativeConfig,
        routes::{frame_socket, render_frame},
        source_chunks::{SourceChunkService, SourceChunkServiceConfig},
    },
    sam_mask_store::SamMaskStore,
    server_services::{isolate_view_recipe, BlockingWorkLimiter},
    session_store::SessionStore,
    upload_store::{UploadStore, UPLOAD_CHUNK_SIZE},
    vessel_tracing,
    views::store::ViewStore,
    views::{
        annotation_snapshots::{
            create_annotation_snapshot, get_annotation_snapshot, list_annotation_snapshots,
        },
        auth::{auth_gate, auth_guest_login, auth_login, auth_logout, auth_policy, auth_session},
        models::{get_model_preview_artifact, list_models, set_model_alias, set_model_archived},
        saved_views::{
            create_bookmark, create_movie, delete_bookmark, delete_movie, get_bookmark, get_movie,
            get_shared_view, list_bookmarks, list_movies, list_shared_views,
            movie_keyframe_thumbnail, revoke_shared_view, share_bookmark, share_current_view,
            update_bookmark, update_movie,
        },
    },
};
#[cfg(feature = "job-sam")]
use crate::{
    checkpoint_digest_cache::CheckpointDigestCache,
    model_catalog::BaseModelRuntime,
    sam::routes::{
        clear_sam_work_area, create_sam_mask_session, create_sam_work_area,
        delete_sam_mask_session, delete_sam_work_area, get_sam_work_area,
        get_sam_work_area_preview, list_sam_work_areas, patch_sam_mask_session, sam_accept,
        sam_cancel_propagation, sam_commit_propagation, sam_correct_propagation, sam_preview,
        sam_propagation_slice, sam_propagation_status, sam_start_propagation, update_sam_work_area,
    },
    sam_worker::SamWorker,
};
use axum::{
    extract::{DefaultBodyLimit, Request},
    http::{header, HeaderName, HeaderValue, Method},
    middleware::{self, Next},
    response::Response,
    Router,
};
#[cfg(feature = "job-sam")]
use blockflow::sam::Sam2Variant;

use clap::Parser;
use newvolim_api_contracts::endpoints;
use newvolim_io::LocalSourcePolicy;
use newvolim_portable::session::DatasetPixels;
use newvolim_protocol::{CatalogScanMode, DatasetId};
#[cfg(feature = "job-sam")]
use newvolim_protocol::{
    ModelTrainingScope, OrthogonalPlane, SegmentationDimensionality,
    SegmentationModelRevision, SegmentationPromptCapability, SegmentationTaskKind,
    MAX_SAM_MASK_PATCH_BYTES,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{atomic::AtomicU64, Arc, RwLock},
    time::Duration,
};
use tokio::sync::mpsc;
use tower_http::{
    compression::{CompressionLayer, CompressionLevel},
    cors::CorsLayer,
    decompression::RequestDecompressionLayer,
    services::ServeDir,
};

/// Request body limit of whole fittings and link sets (about 400 000 links).
const FITTING_BODY_LIMIT: usize = 128 * 1024 * 1024;
/// Request body limit (decompressed JSON) of routes that carry whole viewer snapshots: whole-organ
/// views hold one deformation document per layer (76 three-axis B-spline fields).
const SNAPSHOT_BODY_LIMIT: usize = 32 * 1024 * 1024;
/// Request body limit (decompressed JSON) of a layer deformation edit: the largest admitted field
/// (`BSPLINE_MAX_TOTAL_CONTROL_POINTS` knots, three incompressible f64 components, encoded) is
/// below 17 MB.
pub(crate) const DEFORMATION_BODY_LIMIT: usize = 32 * 1024 * 1024;
const REVALIDATE_CACHE_CONTROL: HeaderValue = HeaderValue::from_static("no-cache");
const IMMUTABLE_CACHE_CONTROL: HeaderValue =
    HeaderValue::from_static("public, max-age=31536000, immutable");

fn fingerprinted_asset_path(path: &str) -> bool {
    if path.starts_with("/v1/") {
        return false;
    }
    let Some(file_name) = path.rsplit('/').next() else {
        return false;
    };
    let Some((stem, _extension)) = file_name.rsplit_once('.') else {
        return false;
    };
    let Some((_name, fingerprint)) = stem.rsplit_once('-') else {
        return false;
    };
    let fingerprint = fingerprint.strip_suffix("_bg").unwrap_or(fingerprint);
    fingerprint.len() >= 16 && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn cache_response_by_resource_identity(request: Request, next: Next) -> Response {
    let immutable = fingerprinted_asset_path(request.uri().path());
    let mut response = next.run(request).await;
    if response
        .extensions()
        .get::<crate::http::response::ContentAddressedResponse>()
        .is_some()
        && response.headers().contains_key(header::CACHE_CONTROL)
    {
        return response;
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        if immutable {
            IMMUTABLE_CACHE_CONTROL
        } else {
            REVALIDATE_CACHE_CONTROL
        },
    );
    response
}

#[cfg(feature = "job-sam")]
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

#[cfg(feature = "job-sam")]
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

pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    serve(Args::parse(), None).await
}

/// Serve ROZT inside another process (the desktop app). `args` are the server's command-line
/// arguments without the program name; `listener` is an already bound socket, so the host
/// knows the address before the stores open. `--bind` is ignored in favour of `listener`.
pub async fn run_embedded<I, T>(
    args: I,
    listener: std::net::TcpListener,
) -> Result<(), Box<dyn std::error::Error>>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let args = Args::try_parse_from(
        std::iter::once(std::ffi::OsString::from("newvolim-server"))
            .chain(args.into_iter().map(Into::into)),
    )?;
    if args.command.is_some() {
        return Err("an embedded ROZT server does not run administration commands".into());
    }
    listener.set_nonblocking(true)?;
    serve(args, Some(listener)).await
}

async fn serve(
    args: Args,
    listener: Option<std::net::TcpListener>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(feature = "job-sam"))]
    if args.sam_checkpoint.is_some()
        || args.sam2_small_checkpoint.is_some()
        || args.sam2_base_plus_checkpoint.is_some()
        || args.sam2_large_checkpoint.is_some()
        || args.sam1_checkpoint.is_some()
    {
        return Err("SAM checkpoints require the job-sam feature".into());
    }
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
        run_admin_command(&auth.accounts(), command)?;
        return Ok(());
    }
    if args.allow_root.is_empty() {
        return Err("at least one --allow-root is required when serving ROZT".into());
    }
    let auth = AuthStore::open_with_login_worker_capacity(
        &auth_db,
        args.auth == AuthMode::Required,
        args.secure_cookie,
        args.session_lifetime_hours,
        args.login_worker_capacity,
    )?;
    if auth.authentication().required() && auth.accounts().enabled_user_count()? == 0 {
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
            gpu_cache_max_bytes: args.palace_gpu_cache_max_bytes,
            cached_datasets: args.palace_cached_datasets,
            devices: args.palace_device,
        },
    ));
    let search_status_policy = LocalSourcePolicy::new(if args.search_status_root.is_empty() {
        args.allow_root.clone()
    } else {
        args.search_status_root.clone()
    })?;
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
    let sam_checkpoint = args.sam_checkpoint.clone();
    #[cfg(not(feature = "job-sam"))]
    let models = Vec::new();
    #[cfg(feature = "job-sam")]
    let models = {
        let mut checkpoint_digests = CheckpointDigestCache::open(state_root.as_deref());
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
        models
    };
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
    let jobs = crate::jobs::store::open_job_store(crate::jobs::store::config::JobStoreConfig {
        root: args
            .job_dir
            .or_else(default_job_dir)
            .ok_or("no writable job directory")?,
        compute: crate::jobs::store::config::JobComputeProfile {
            maximum_memory_per_node: maximum_memory,
            cpus_per_node: args.job_cpus_per_node,
            gpus_per_node: args.job_gpus_per_node,
            gpu_kind: args.job_gpu_kind,
            wall_time_seconds: args.job_wall_time_seconds,
            scratch_bytes: args.job_scratch_bytes,
            local_concurrency: args.job_local_concurrency,
            local_total_memory: args.job_local_total_memory.unwrap_or_else(|| {
                maximum_memory.saturating_mul(args.job_local_concurrency.max(1) as u64)
            }),
            local_gpu_capacity: args
                .job_local_gpu_capacity
                .unwrap_or(args.job_gpus_per_node),
            slurm,
        },
        models: crate::jobs::store::config::SegmentationModels {
            sam_checkpoint,
            sam2_small_checkpoint: args.sam2_small_checkpoint.clone(),
            sam2_base_plus_checkpoint: args.sam2_base_plus_checkpoint.clone(),
            sam2_large_checkpoint: args.sam2_large_checkpoint.clone(),
            sam1_checkpoint: args.sam1_checkpoint.clone(),
            cellpose,
            stardist,
        },
        workflows: crate::jobs::store::config::WorkflowExecutables {
            registration: args.registration_job_executable.clone(),
            bead: args.bead_job_executable.clone(),
            search: args.search_job_executable.clone(),
            runner: args.job_runner.clone(),
        },
        output_roots,
    })?;
    let model_catalog = ModelCatalog::new(models, jobs.model_registry_root());
    let mut output_publications =
        crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone())
            .publication_coordinator()
            .subscribe();
    let pixel_cache_capacity = if args.source_cache_bytes == 0 {
        (maximum_memory / 4).min(512 * 1024 * 1024)
    } else {
        args.source_cache_bytes
    };
    // The cache is admitted against this budget; keep room for job pixel reads beside it.
    let pixels = DatasetPixels::new(
        maximum_memory.max(pixel_cache_capacity.saturating_mul(2)),
        pixel_cache_capacity,
    );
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
    crate::deformation_store::configure(state_root.as_deref());
    let views = match &state_root {
        Some(root) => ViewStore::open(root.join("views"))?,
        None => ViewStore::default(),
    };
    let search_status = crate::search_status::SearchStatusStore::open(
        state_root.as_deref(),
        search_status_policy,
        crate::search_status::store::parse_source_args(&args.search_status)?,
    )?;
    let fittings = crate::fittings::FittingStore::open(state_root.as_ref().map(|root| root.join("fittings")))?;
    let uploads = UploadStore::open(
        state_root
            .as_ref()
            .map(|root| root.join("uploads"))
            .unwrap_or_else(|| std::env::temp_dir().join("rozt-uploads")),
    )?;
    let dataset_versions = DatasetVersionStore::open(state_root.as_deref())?;
    let sessions = SessionStore::with_pixels(pixels)
        .with_dataset_versions(dataset_versions)
        .with_physical_state(
            state_root
                .as_ref()
                .map(|root| root.join("physical-objects")),
        );
    let scientific_sessions =
        crate::session_store::ScientificSessionProvider::new(sessions.clone());
    jobs.install_scientific_sessions(scientific_sessions.clone())?;
    if !sessions.prewarm_portable_renderer() {
        eprintln!("portable WGPU renderer unavailable; CPU fallback remains enabled");
    }
    let catalog_scan = CatalogScanCoordinator::default();
    catalog_scan.initialize(catalog_revision, datasets.len());
    let catalog_identity = CatalogIdentityIndex::build(&datasets, &overlays)?;
    let render_extensions = Arc::new(newvolim_render::RenderExtensions::builtin().clone());
    let features = FeatureStore::with_state_root_and_sessions(
        state_root,
        scientific_sessions.revisions(),
        render_extensions,
    );
    let source_chunks = SourceChunkService::new(source_chunk_service_config(
        args.source_chunk_concurrent_bytes,
    )?)?;
    let blocking_work = BlockingWorkLimiter::new(8)?;
    let catalog = Arc::new(RwLock::new(Arc::new(LiveCatalogSnapshot {
        identity: catalog_identity,
        datasets,
        overlays,
        fingerprints: HashMap::new(),
        entries: dataset_entries,
        plates: plate_catalog,
        collections: registry_config.collections.clone(),
        revision: catalog_revision,
    })));
    let annotations = AnnotationStore::with_session_authority(sessions.clone());
    let catalog_query = CatalogQuery::new(
        catalog.clone(),
        catalog_scan.clone(),
        registry_config.clone(),
        sessions.clone(),
    );
    let catalog_context = CatalogContext::new(
        catalog.clone(),
        catalog_scan.clone(),
        registry_config.clone(),
        sessions.clone(),
        annotations.clone(),
        features.clone(),
    );
    let catalog_publication = CatalogCommandAdapter::publisher(catalog_context.clone());
    let state = AppState {
        #[cfg(not(test))]
        catalog_query,
        #[cfg(not(test))]
        catalog_publisher: catalog_publication,
        catalog,
        catalog_scan,
        registry_config,
        render_queue,
        source_chunks,
        blocking_work,
        next_session_id: Arc::new(AtomicU64::new(1)),
        annotations,
        sessions,
        features,
        jobs,
        uploads,
        auth,
        model_catalog,
        #[cfg(feature = "job-sam")]
        sam: args.sam_checkpoint.map(SamWorker::start),
        sam_masks,
        annotation_snapshots,
        movies,
        views,
        search_status,
        fittings,
    };
    for root in state
        .registry_config
        .sources
        .iter()
        .filter(|source| source.writable)
        .filter_map(|source| source.root.as_deref())
    {
        crate::catalog::storage::recover_catalog_moves(root)?;
    }
    let evicting_sessions = state.sessions.clone();
    let invalidating_features = state.features.clone();
    let invalidating_annotations = state.annotations.clone();
    let managed_catalog_config = state.registry_config.clone();
    let dataset_change_hook = Arc::new(move |dataset: &DatasetId, root: &Path| {
        crate::catalog::lifecycle::publication::mark_managed_catalog_generation(
            &managed_catalog_config,
            root,
        )?;
        evicting_sessions.evict_dataset(dataset.as_str(), root)?;
        let changed = HashSet::from([root.to_owned()]);
        invalidating_features.invalidate_roots(&changed)?;
        invalidating_annotations.invalidate_roots(&changed)?;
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
    crate::jobs::recovery::service::JobRecovery::recover(
        &state.jobs,
        input_version_validator,
        vec![dataset_change_hook],
    )?;
    // Reconcile the only cross-store operation by its shared durable identity.  Prepared
    // intents without matching SQLite tombstones never gained clear authority and are aborted;
    // matching pairs are resumed idempotently before the API is served.
    let clear_coordinator =
        crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .coordinator();
    for (clear_id, job_ids) in clear_coordinator.prepared_clear_intents()? {
        clear_coordinator.reconcile_prepared_clear(
            &clear_id,
            state.auth.job_clears().matches(&clear_id, &job_ids)?,
        )?;
    }
    state.uploads.reconcile_leases(
        &crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
            .active_job_ids()?,
    )?;
    let app = app_router(state.clone(), args.cors_origin, args.page_dir);
    // Open the socket before scheduling the expensive recursive metadata scan. This makes the
    // page and health endpoints reachable while the initial registry is populated in the
    // background, even when the configured root is a high-latency network filesystem.
    let listener = match listener {
        Some(listener) => tokio::net::TcpListener::from_std(listener)?,
        None => tokio::net::TcpListener::bind(args.bind).await?,
    };
    let registry_state = state.clone();
    let registry_catalog_context = catalog_context;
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
        if let Err(error) = catalog_publisher(CatalogRouteState::from(&registry_state))
            .rescan_now(false, false, CatalogScanMode::Incremental)
            .await
        {
            mark_catalog_scan_failed(&registry_catalog_context, error.into_message());
        } else {
            for root in registry_state
                .registry_config
                .sources
                .iter()
                .filter(|source| source.writable)
                .filter_map(|source| source.root.as_deref())
            {
                if let Err(error) = crate::catalog::storage::retire_reconciled_catalog_moves(root) {
                    eprintln!("catalog move journal reconciliation failed: {error}");
                }
            }
        }
        let mut retry_publications = tokio::time::interval(Duration::from_secs(5));
        let mut verified_audits = tokio::time::interval(Duration::from_secs(60 * 60));
        // `interval` ticks immediately; the startup scan just completed, so schedule the first
        // unmanaged-root verification one hour from now instead of repeating it at once.
        verified_audits.tick().await;
        loop {
            let (received, audit_due) = tokio::select! {
                received = output_publications.recv() => (Some(received), false),
                _ = retry_publications.tick() => (None, false),
                _ = verified_audits.tick() => (None, true),
            };
            if audit_due {
                let status = registry_state.catalog_scan.status();
                let due = status
                    .next_full_audit_due_ms
                    .is_none_or(|due| due <= unix_now_ms());
                if due && !status.running {
                    if let Ok(mut status) = registry_state.catalog_scan.status.write() {
                        status.running = true;
                        status.mode = CatalogScanMode::FullAudit;
                        status.phase = "queued".into();
                        status.started_at_ms = Some(unix_now_ms());
                    }
                    if let Err(error) = catalog_publisher(CatalogRouteState::from(&registry_state))
                        .rescan_now(true, true, CatalogScanMode::FullAudit)
                        .await
                    {
                        mark_catalog_scan_failed(&registry_catalog_context, error.into_message());
                    }
                }
                continue;
            }
            let publications = match received {
                None | Some(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    crate::jobs::application::store_service::JobApplicationStore::new(
                        registry_state.jobs.clone(),
                    )
                    .publication_coordinator()
                    .pending()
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
                match catalog_publisher(CatalogRouteState::from(&registry_state))
                    .publish(publication)
                    .await
                {
                    Ok(_) => {
                        if let Err(message) =
                            crate::jobs::application::store_service::JobApplicationStore::new(
                                registry_state.jobs.clone(),
                            )
                            .publication_coordinator()
                            .acknowledge(&publication_id)
                        {
                            mark_catalog_scan_failed(&registry_catalog_context, message);
                        }
                    }
                    Err(error) => {
                        mark_catalog_scan_failed(&registry_catalog_context, error.into_message())
                    }
                }
            }
        }
    });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

/// `$XDG_STATE_HOME`, else `~/.local/state`; on Windows (no `HOME`) `%LOCALAPPDATA%`.
fn state_home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
}

/// `--source-chunk-concurrent-bytes` must admit at least one maximum-size request, or such a
/// request would be refused forever.
fn source_chunk_service_config(
    maximum_concurrent_bytes: usize,
) -> Result<SourceChunkServiceConfig, String> {
    let minimum = crate::render::source_chunks::MAX_CHARGE_PER_REQUEST;
    if maximum_concurrent_bytes < minimum {
        return Err(format!(
            "--source-chunk-concurrent-bytes {maximum_concurrent_bytes} is below one maximum-size source request ({minimum} bytes)"
        ));
    }
    Ok(SourceChunkServiceConfig {
        maximum_concurrent_bytes,
        ..SourceChunkServiceConfig::default()
    })
}

fn default_state_dir() -> Option<PathBuf> {
    state_home().map(|root| root.join("rozt/reviews"))
}

fn default_job_dir() -> Option<PathBuf> {
    state_home().map(|root| root.join("rozt/jobs"))
}

fn default_auth_db() -> Option<PathBuf> {
    state_home().map(|root| root.join("rozt/auth.sqlite3"))
}

fn run_admin_command(
    accounts: &crate::auth_store::AccountStore,
    command: Command,
) -> Result<(), String> {
    match command {
        Command::Users { command } => match command {
            UserCommand::Add {
                username,
                password_stdin,
                readonly,
            } => accounts.add_user(&username, &read_password(password_stdin, true)?, readonly)?,
            UserCommand::Readonly { username, off } => accounts.set_readonly(&username, !off)?,
            UserCommand::Guest { command } => match command {
                GuestCommand::Enable { writable } => accounts.set_guest(true, writable)?,
                GuestCommand::Disable => accounts.set_guest(false, false)?,
            },
            UserCommand::SetPassword {
                username,
                password_stdin,
            } => accounts.set_password(&username, &read_password(password_stdin, true)?)?,
            UserCommand::Disable { username } => accounts.disable_user(&username)?,
            UserCommand::List => {
                for user in accounts.users()? {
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

pub(super) fn app_router(
    state: AppState,
    cors_origins: Vec<HeaderValue>,
    page_dir: Option<PathBuf>,
) -> Router {
    let auth = (state.auth.authentication(), state.auth.audit_events());
    let view_sessions = state.auth.view_sessions();
    let router = Router::new()
        .bound_json_route::<endpoints::Health, _, _>(health)
        .bound_json_route::<endpoints::VesselTracingPreview, _, _>(vessel_tracing::preview)
        .bound_json_route::<endpoints::AuthSessionRoute, _, _>(auth_session)
        .bound_json_route::<endpoints::AuthLogin, _, _>(auth_login)
        .bound_json_route::<endpoints::AuthGuest, _, _>(auth_guest_login)
        .bound_json_route::<endpoints::AuthLogout, _, _>(auth_logout)
        .bound_json_route::<endpoints::AuthPolicy, _, _>(auth_policy)
        .bound_json_route::<endpoints::ResolveDatasetCatalog, _, _>(resolve_dataset_catalog)
        .bound_json_route::<endpoints::ModelsList, _, _>(list_models)
        .bound_json_route::<endpoints::ModelsAliasSet, _, _>(set_model_alias)
        .bound_json_route::<endpoints::ModelsArchiveSet, _, _>(set_model_archived)
        .bound_transport_route::<endpoints::ModelsPreviewArtifact, _, _>(get_model_preview_artifact)
        .bound_json_route::<endpoints::AnnotationSnapshotsGet, _, _>(get_annotation_snapshot)
        .bound_transport_route::<endpoints::RenderFrame, _, _>(render_frame)
        .bound_transport_route::<endpoints::FrameSocket, _, _>(frame_socket)
        .bound_json_route::<endpoints::ListDatasets, _, _>(list_datasets)
        .bound_json_route::<endpoints::InvalidateDataset, _, _>(invalidate_dataset)
        .bound_json_route::<endpoints::CatalogDirectories, _, _>(list_catalog_directories)
        .bound_json_route::<endpoints::CatalogCreateDirectory, _, _>(create_catalog_directory)
        .bound_json_route::<endpoints::CatalogMove, _, _>(move_catalog_datasets)
        .bound_json_route::<endpoints::DatasetsScanStatus, _, _>(catalog_scan_status)
        .bound_json_route::<endpoints::DatasetsRescan, _, _>(rescan_datasets)
        .bound_json_route::<endpoints::DatasetsMetadataRefresh, _, _>(
            refresh_dataset_metadata_catalog,
        )
        .bound_json_route::<endpoints::DatasetsMetadataPatch, _, _>(patch_dataset_metadata)
        .bound_json_route::<endpoints::CollectionsList, _, _>(list_collections)
        .bound_json_route::<endpoints::CollectionsRescan, _, _>(rescan_collections)
        .bound_json_route::<endpoints::CollectionsGet, _, _>(get_collection)
        .bound_json_route::<endpoints::CollectionsRefreshMetadata, _, _>(
            refresh_collection_metadata,
        )
        .bound_json_route::<endpoints::CollectionsEmbedding, _, _>(get_collection_embedding)
        .bound_json_route::<endpoints::CollectionsQueryEmbedding, _, _>(query_collection_embedding)
        .bound_transport_layered_route::<endpoints::CollectionsQueryEmbeddingColumnar, _, _, _>(
            query_collection_embedding_columnar,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::CollectionsQueryHistogram, _, _>(query_collection_histogram)
        .bound_json_route::<endpoints::CollectionsLookupObjects, _, _>(lookup_collection_objects)
        .bound_transport_route::<endpoints::CollectionsObjectCrop, _, _>(get_collection_object_crop)
        .bound_json_route::<endpoints::ListPlates, _, _>(list_plates)
        .bound_json_route::<endpoints::GetPlate, _, _>(get_plate)
        .bound_json_route::<endpoints::JobDefinitions, _, _>(job_definitions)
        .bound_json_route::<endpoints::JobsCompatibility, _, _>(job_definition_compatibility)
        .bound_json_route::<endpoints::CompatibleJobDefinitionsRoute, _, _>(
            compatible_job_definitions,
        )
        .bound_json_route::<endpoints::CreateJobLaunchDraft, _, _>(create_job_launch_draft)
        .bound_json_route::<endpoints::JobsDraftsGet, _, _>(get_job_launch_draft)
        .bound_json_route::<endpoints::JobsDraftsPatch, _, _>(patch_job_launch_draft)
        .bound_json_route::<endpoints::JobsDraftsDelete, _, _>(delete_job_launch_draft)
        .bound_json_route::<endpoints::SubmitJobBatch, _, _>(submit_job_batch)
        .bound_json_route::<endpoints::JobsBatchGet, _, _>(job_batch_summary)
        .bound_json_route::<endpoints::JobsBatchCancel, _, _>(cancel_job_batch)
        .bound_json_route::<endpoints::JobsOutputRoots, _, _>(job_output_roots)
        .bound_json_route::<endpoints::UploadsCreate, _, _>(create_upload)
        .bound_json_route::<endpoints::UploadsStatus, _, _>(get_upload)
        .bound_json_route::<endpoints::UploadsDelete, _, _>(delete_upload)
        .bound_json_route::<endpoints::UploadsComplete, _, _>(complete_upload)
        .bound_transport_layered_route::<endpoints::UploadsAppend, _, _, _>(
            append_upload,
            DefaultBodyLimit::max(UPLOAD_CHUNK_SIZE),
        )
        .bound_json_route::<endpoints::ListJobs, _, _>(list_jobs)
        .bound_json_route::<endpoints::SubmitJob, _, _>(submit_job)
        .bound_json_route::<endpoints::JobProjection, _, _>(job_projection)
        .bound_transport_route::<endpoints::JobsProjections, _, _>(job_projection_notifications)
        .bound_json_route::<endpoints::JobsClearCompleted, _, _>(clear_completed_jobs)
        .bound_json_route::<endpoints::JobDetailRoute, _, _>(job_detail)
        .bound_json_route::<endpoints::JobsClear, _, _>(clear_job)
        .bound_json_route::<endpoints::JobsProgress, _, _>(job_progress)
        .bound_json_route::<endpoints::JobsEvents, _, _>(job_events)
        .bound_json_route::<endpoints::JobsStdout, _, _>(job_stdout)
        .bound_json_route::<endpoints::JobsStderr, _, _>(job_stderr)
        .bound_transport_route::<endpoints::JobsArtifact, _, _>(job_artifact)
        .bound_json_route::<endpoints::JobsCancel, _, _>(cancel_job)
        .bound_json_route::<endpoints::JobsPause, _, _>(pause_job)
        .bound_json_route::<endpoints::JobsResume, _, _>(resume_job)
        .bound_json_route::<endpoints::JobsApprove, _, _>(approve_job_review)
        .bound_json_route::<endpoints::JobsReject, _, _>(reject_job_review)
        .bound_json_route::<endpoints::JobsPreview, _, _>(job_label_preview)
        .bound_transport_route::<endpoints::JobsPreviewTile, _, _>(job_label_preview_tile)
        .bound_transport_route::<endpoints::JobsPreviewPlaneTile, _, _>(
            job_label_preview_plane_tile,
        )
        .bound_json_route::<endpoints::JobsRetryCleanup, _, _>(retry_job_cleanup)
        .bound_json_route::<endpoints::JobsRetry, _, _>(retry_job)
        .bound_transport_route::<endpoints::DatasetZarr, _, _>(read_zarr_asset)
        .bound_transport_route::<endpoints::DatasetsThumbnail, _, _>(dataset_thumbnail)
        .bound_json_route::<endpoints::DatasetImageDescriptor, _, _>(dataset_image_descriptor)
        .bound_json_route::<endpoints::DatasetMetadataGet, _, _>(dataset_image_metadata)
        .bound_json_route::<endpoints::DatasetMetadataReplace, _, _>(replace_dataset_image_metadata)
        .bound_json_route::<endpoints::DatasetFeatures, _, _>(dataset_features)
        .bound_json_route::<endpoints::DatasetFeaturePresence, _, _>(dataset_feature_presence)
        .bound_json_route::<endpoints::AnnotationSnapshotsList, _, _>(list_annotation_snapshots)
        .bound_json_route::<endpoints::AnnotationSnapshotsCreate, _, _>(create_annotation_snapshot)
        .bound_json_route::<endpoints::MoviesList, _, _>(list_movies)
        .bound_json_limited_route::<endpoints::MoviesCreate, _, _>(create_movie, SNAPSHOT_BODY_LIMIT)
        .bound_json_route::<endpoints::MoviesGet, _, _>(get_movie)
        .bound_json_limited_route::<endpoints::MoviesUpdate, _, _>(update_movie, SNAPSHOT_BODY_LIMIT)
        .bound_json_route::<endpoints::MoviesDelete, _, _>(delete_movie)
        .bound_transport_route::<endpoints::MoviesThumbnail, _, _>(movie_keyframe_thumbnail)
        .bound_json_route::<endpoints::BookmarksList, _, _>(list_bookmarks)
        .bound_json_limited_route::<endpoints::BookmarksCreate, _, _>(create_bookmark, SNAPSHOT_BODY_LIMIT)
        .bound_json_route::<endpoints::BookmarksGet, _, _>(get_bookmark)
        .bound_json_limited_route::<endpoints::BookmarksUpdate, _, _>(update_bookmark, SNAPSHOT_BODY_LIMIT)
        .bound_json_route::<endpoints::BookmarksDelete, _, _>(delete_bookmark)
        .bound_json_route::<endpoints::BookmarksShare, _, _>(share_bookmark)
        .bound_json_route::<endpoints::SharedViewsList, _, _>(list_shared_views)
        .bound_json_limited_route::<endpoints::SharedViewsCreate, _, _>(
            share_current_view,
            SNAPSHOT_BODY_LIMIT,
        )
        .bound_json_route::<endpoints::SharedViewsGet, _, _>(get_shared_view)
        .bound_json_route::<endpoints::SharedViewsRevoke, _, _>(revoke_shared_view);
    #[cfg(feature = "job-sam")]
    let router = router
        .bound_json_route::<endpoints::SamWorkAreaList, _, _>(list_sam_work_areas)
        .bound_json_route::<endpoints::SamWorkAreaCreate, _, _>(create_sam_work_area)
        .bound_json_route::<endpoints::SamWorkAreaRead, _, _>(get_sam_work_area)
        .bound_json_route::<endpoints::SamWorkAreaEdit, _, _>(update_sam_work_area)
        .bound_json_route::<endpoints::SamWorkAreaDelete, _, _>(delete_sam_work_area)
        .bound_transport_route::<endpoints::SamWorkAreaPreview, _, _>(get_sam_work_area_preview)
        .bound_json_route::<endpoints::SamWorkAreaClear, _, _>(clear_sam_work_area)
        .bound_transport_route::<endpoints::SamPreview, _, _>(sam_preview)
        .bound_json_route::<endpoints::SamMaskSessionCreate, _, _>(create_sam_mask_session)
        .bound_transport_layered_route::<endpoints::SamMaskSessionEdit, _, _, _>(
            patch_sam_mask_session,
            DefaultBodyLimit::max(MAX_SAM_MASK_PATCH_BYTES),
        )
        .bound_transport_layered_route::<endpoints::SamMaskSessionDelete, _, _, _>(
            delete_sam_mask_session,
            DefaultBodyLimit::max(MAX_SAM_MASK_PATCH_BYTES),
        )
        .bound_json_route::<endpoints::SamAccept, _, _>(sam_accept)
        .bound_json_route::<endpoints::SamPropagationStart, _, _>(sam_start_propagation)
        .bound_json_route::<endpoints::SamPropagationStatus, _, _>(sam_propagation_status)
        .bound_json_route::<endpoints::SamPropagationCancel, _, _>(sam_cancel_propagation)
        .bound_transport_route::<endpoints::SamPropagationSlice, _, _>(sam_propagation_slice)
        .bound_json_route::<endpoints::SamPropagationCorrect, _, _>(sam_correct_propagation)
        .bound_json_route::<endpoints::SamPropagationCommit, _, _>(sam_commit_propagation);
    let router = router
        .bound_transport_layered_route::<endpoints::LabelsRawPlaneTile, _, _, _>(
            dataset_label_plane_ids,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::LabelsValue, _, _>(dataset_label_value)
        .bound_transport_layered_route::<endpoints::ObjectsQuery, _, _, _>(
            dataset_objects,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::ObjectCategories, _, _>(dataset_object_categories)
        .bound_json_route::<endpoints::ObjectsRow, _, _>(dataset_object_row)
        .bound_json_route::<endpoints::TrackingTrack, _, _>(dataset_tracking_track)
        .bound_json_route::<endpoints::TrackingLineage, _, _>(dataset_tracking_lineage)
        .bound_json_route::<endpoints::TrackingOverview, _, _>(dataset_tracking_overview)
        .bound_json_route::<endpoints::TrackingAnnotations, _, _>(dataset_lineage_annotations)
        .bound_json_route::<endpoints::TrackingAnnotationsMutate, _, _>(
            mutate_dataset_lineage_annotations,
        )
        .bound_json_route::<endpoints::TrackingResolve, _, _>(dataset_tracking_resolve)
        .bound_json_route::<endpoints::TrackingTrails, _, _>(dataset_tracking_trails)
        .bound_json_route::<endpoints::TrackingSeries, _, _>(dataset_tracking_series)
        .bound_json_route::<endpoints::TrackingSeriesBatch, _, _>(dataset_tracking_series_batch)
        .bound_json_route::<endpoints::TrackingBand, _, _>(dataset_tracking_band)
        .bound_json_route::<endpoints::TrackingEdits, _, _>(mutate_dataset_tracking)
        .bound_json_route::<endpoints::ObjectsItem, _, _>(dataset_object_item)
        .bound_json_route::<endpoints::ObjectsReview, _, _>(dataset_object_review)
        .bound_json_route::<endpoints::ObjectsReviewEdit, _, _>(mutate_dataset_object_review)
        .bound_json_route::<endpoints::ObjectGatePlot, _, _>(dataset_object_gate_plot)
        .bound_json_route::<endpoints::ObjectGateEvaluate, _, _>(dataset_object_gate_evaluate)
        .bound_transport_route::<endpoints::ObjectExport, _, _>(dataset_object_export)
        .bound_json_route::<endpoints::ObjectReviewFromGate, _, _>(
            mutate_dataset_object_review_from_gate,
        )
        .bound_json_route::<endpoints::SegmentationsTrash, _, _>(trash_dataset_segmentation)
        .bound_json_route::<endpoints::LabelsReview, _, _>(dataset_label_review)
        .bound_json_route::<endpoints::LabelsReviewEdit, _, _>(mutate_dataset_label_review)
        .bound_json_route::<endpoints::LabelsReviewItem, _, _>(dataset_label_review_item)
        .bound_json_route::<endpoints::SegmentMapStatusRoute, _, _>(dataset_segment_map)
        .bound_json_route::<endpoints::SegmentMapMerge, _, _>(merge_dataset_segments)
        .bound_json_route::<endpoints::SegmentMapUndo, _, _>(undo_dataset_segment_map)
        .bound_json_route::<endpoints::SegmentMapRedo, _, _>(redo_dataset_segment_map)
        .bound_json_route::<endpoints::SegmentMapSplit, _, _>(split_dataset_segment)
        .bound_json_route::<endpoints::SegmentMapDetach, _, _>(detach_dataset_fragment)
        .bound_json_route::<endpoints::LabelsPaint, _, _>(paint_dataset_label)
        .bound_json_route::<endpoints::LabelsSurfacePaint, _, _>(paint_dataset_surface_label)
        .bound_json_route::<endpoints::LabelsCreate, _, _>(create_dataset_label)
        .bound_json_route::<endpoints::SegmentInfoRoute, _, _>(dataset_segment_info)
        .bound_json_route::<endpoints::SegmentationsTrashList, _, _>(dataset_segmentation_trash)
        .bound_json_route::<endpoints::SegmentationsRestore, _, _>(restore_dataset_segmentation)
        .bound_json_route::<endpoints::DatasetRegions, _, _>(dataset_region_counts)
        .bound_json_route::<endpoints::DatasetPlaneProfile, _, _>(dataset_plane_profile)
        .bound_json_route::<endpoints::DatasetSpectrum, _, _>(dataset_spectrum)
        .bound_json_route::<endpoints::DisplayChannels, _, _>(dataset_channels)
        .bound_json_route::<endpoints::DisplayChannelEdit, _, _>(set_dataset_channel)
        .bound_json_route::<endpoints::AnnotationsInstanceSources, _, _>(instance_annotation_layers)
        .bound_json_route::<endpoints::AnnotationsInstanceOwners, _, _>(instance_annotation_owners)
        .bound_json_route::<endpoints::DatasetImageGroup, _, _>(dataset_image_group)
        .bound_json_route::<endpoints::DisplayLayerAdd, _, _>(add_dataset_layer)
        .bound_json_route::<endpoints::DisplayLayersState, _, _>(set_dataset_image_display_state)
        .bound_transport_layered_route::<endpoints::DisplayTopOverlay, _, _, _>(
            crate::dataset::image_group::routes::set_dataset_top_overlay,
            DefaultBodyLimit::max(32 * 1024 * 1024),
        )
        .bound_json_route::<endpoints::DisplayLayerRemove, _, _>(remove_dataset_layer)
        .bound_json_route::<endpoints::DisplayLayerVisibility, _, _>(set_dataset_layer_visibility)
        .bound_json_route::<endpoints::DisplayLayerOrder, _, _>(move_dataset_layer)
        .bound_json_route::<endpoints::DisplayLayerTransform, _, _>(set_dataset_layer_transform)
        .bound_json_route::<endpoints::DisplayLayerPlacement, _, _>(set_dataset_layer_placement)
        .bound_json_limited_route::<endpoints::DisplayLayerDeformation, _, _>(
            set_dataset_layer_deformation,
            DEFORMATION_BODY_LIMIT,
        )
        .bound_json_route::<endpoints::DisplayLayerDeformationReload, _, _>(
            reload_dataset_layer_deformation,
        )
        .bound_json_route::<endpoints::DisplayLayerDeformations, _, _>(dataset_layer_deformations)
        .bound_json_limited_route::<endpoints::DisplayComparisonRestore, _, _>(
            restore_image_comparison,
            SNAPSHOT_BODY_LIMIT,
        )
        .bound_transport_route::<endpoints::DisplayInstanceOverlays, _, _>(
            dataset_instance_overlays,
        )
        .bound_transport_route::<endpoints::ObjectsMarkers3d, _, _>(dataset_object_markers)
        .bound_transport_layered_route::<endpoints::PhysicalObjectsList, _, _, _>(
            physical_objects,
            DefaultBodyLimit::max(16 * 1024 * 1024),
        )
        .bound_transport_layered_route::<endpoints::PhysicalObjectsImport, _, _, _>(
            import_physical_objects,
            DefaultBodyLimit::max(16 * 1024 * 1024),
        )
        .bound_transport_layered_route::<endpoints::PhysicalObjectsClear, _, _, _>(
            clear_physical_objects,
            DefaultBodyLimit::max(16 * 1024 * 1024),
        )
        .bound_json_route::<endpoints::PhysicalObjectsGroup,_,_>(group_physical_objects)
        .bound_json_route::<endpoints::PhysicalObjectsDisplay, _, _>(edit_physical_object)
        .bound_json_route::<endpoints::PhysicalObjectsDelete, _, _>(remove_physical_object)
        .bound_json_route::<endpoints::AnnotationsLayers, _, _>(annotation_layers)
        .bound_json_route::<endpoints::AnnotationsLayerCreate, _, _>(create_annotation_layer)
        .bound_json_route::<endpoints::AnnotationsProjection, _, _>(annotation_projection)
        .bound_json_route::<endpoints::AnnotationHandlesProject, _, _>(annotation_handles_project)
        .bound_json_route::<endpoints::LandmarksSurfacePick, _, _>(landmark_surface_pick)
        .bound_json_route::<endpoints::SceneObjectsSurfacePick,_,_>(scene_objects_surface_pick)
        .bound_json_route::<endpoints::SceneObjectsPick, _, _>(scene_objects_pick)
        .bound_json_route::<endpoints::AnnotationsRoiTables, _, _>(annotation_roi_tables)
        .bound_json_route::<endpoints::AnnotationsRoiImport, _, _>(import_annotation_roi)
        .bound_transport_layered_route::<endpoints::AnnotationsLayer, _, _, _>(
            annotation_layer,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::AnnotationsAdd, _, _, _>(
            add_annotation,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::AnnotationsLayerDelete, _, _, _>(
            delete_annotation_layer,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::AnnotationsGeojsonExport, _, _, _>(
            export_annotation_geojson,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::AnnotationsGeojsonImport, _, _, _>(
            import_annotation_geojson,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::AnnotationsStateReplace, _, _, _>(
            replace_annotation_state,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_json_route::<endpoints::AnnotationsPropertiesPatch, _, _>(
            patch_annotation_properties,
        )
        .bound_json_route::<endpoints::DisplayAnnotationVisibility, _, _>(set_annotation_visibility)
        .bound_json_route::<endpoints::AnnotationsSave, _, _>(save_annotation_layer)
        .bound_json_route::<endpoints::AnnotationsSaveTo, _, _>(save_annotation_to)
        .bound_json_route::<endpoints::AnnotationsSaveRoi, _, _>(save_annotation_roi)
        .bound_json_route::<endpoints::AnnotationsRenest, _, _>(renest_annotation_layer)
        .bound_transport_layered_route::<endpoints::AnnotationsUpdate, _, _, _>(
            update_annotation,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_transport_layered_route::<endpoints::AnnotationsDelete, _, _, _>(
            delete_annotation,
            DefaultBodyLimit::max(annotation_store::model::MAX_ANNOTATION_BYTES),
        )
        .bound_json_route::<endpoints::AnnotationsDetach, _, _>(detach_annotation)
        .bound_json_route::<endpoints::GetSceneSettings, _, _>(dataset_settings)
        .bound_json_route::<endpoints::SetSceneSettings, _, _>(set_dataset_settings)
        .bound_json_route::<endpoints::PortablePlan, _, _>(browser_scene_plan)
        .bound_json_route::<endpoints::PortableSourcePlan, _, _>(browser_source_plan)
        .bound_transport_layered_route::<endpoints::PortableChunks, _, _, _>(
            browser_scene_chunks,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_transport_layered_route::<endpoints::PortableSourceChunks, _, _, _>(
            browser_source_chunks,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_transport_layered_route::<endpoints::PortableSourceContentChunks, _, _, _>(
            browser_source_content_chunks,
            CompressionLayer::new()
                .gzip(true)
                .zstd(true)
                .quality(CompressionLevel::Fastest),
        )
        .bound_json_route::<endpoints::PortableSourceStreamRetire, _, _>(retire_source_stream)
        .bound_json_route::<endpoints::SearchStatusSources, _, _>(list_search_status_sources)
        .bound_json_route::<endpoints::SearchStatusRegister, _, _>(register_search_status_source)
        .bound_json_route::<endpoints::SearchStatusSnapshot, _, _>(get_search_status_snapshot)
        .bound_json_route::<endpoints::SearchStatusEvents, _, _>(get_search_status_events)
        .bound_json_route::<endpoints::SearchStatusQuestions, _, _>(get_search_status_questions)
        .bound_json_route::<endpoints::SearchStatusAnswer, _, _>(answer_search_status_question)
        .bound_json_route::<endpoints::SearchStatusWithdraw, _, _>(withdraw_search_status_decision)
        .bound_json_route::<endpoints::FittingsList, _, _>(crate::fittings::routes::list_fittings)
        .bound_json_route::<endpoints::FittingGet, _, _>(crate::fittings::routes::get_fitting)
        .bound_transport_layered_route::<endpoints::FittingPut, _, _, _>(
            crate::fittings::routes::put_fitting,
            DefaultBodyLimit::max(FITTING_BODY_LIMIT),
        )
        .bound_json_route::<endpoints::FittingArrangements, _, _>(crate::fittings::routes::list_arrangements)
        .bound_json_route::<endpoints::FittingArrangementPut, _, _>(crate::fittings::routes::put_arrangement)
        .bound_json_route::<endpoints::FittingArrangementDelete, _, _>(crate::fittings::routes::delete_arrangement)
        .bound_transport_layered_route::<endpoints::FittingLinkSetPut, _, _, _>(
            crate::fittings::routes::put_link_set,
            DefaultBodyLimit::max(FITTING_BODY_LIMIT),
        )
        .bound_json_route::<endpoints::FittingLinkSetDelete, _, _>(crate::fittings::routes::delete_link_set)
        // A route layer, so the gate sees the matched route pattern it looks the policy up by.
        .route_layer(middleware::from_fn_with_state(auth, auth_gate))
        .route_layer(middleware::from_fn_with_state(
            view_sessions,
            isolate_view_recipe,
        ))
        .with_state(state)
        // Request bodies may be gzip- or zstd-encoded (the UI compresses large JSON bodies). They
        // are inflated as a stream while handlers read them, so each route's body limit applies to
        // the decompressed size and a decompression bomb stops there (413). Other encodings: 415.
        .layer(RequestDecompressionLayer::new().gzip(true).zstd(true))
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
                    header::CONTENT_ENCODING,
                    HeaderName::from_static("x-rozt-view"),
                    HeaderName::from_static(crate::views::auth::CSRF_HEADER_NAME),
                ])
                .allow_credentials(true),
        );
    match page_dir {
        // Static files only where no API route matched; `index.html` for directory requests.
        Some(dir) => router
            .fallback_service(ServeDir::new(dir).precompressed_br().precompressed_gzip())
            // Trunk fingerprints content assets, making them immutable by identity. The HTML
            // shell and unfingerprinted helpers still revalidate so a deployment cannot pair an
            // old index with assets removed by a newer build. API responses retain the historical
            // no-cache policy unless their own route supplies a stronger validator.
            .layer(middleware::from_fn(cache_response_by_resource_identity)),
        None => router,
    }
}

#[cfg(test)]
mod bandwidth_tests {
    use super::fingerprinted_asset_path;

    #[test]
    fn only_content_fingerprinted_assets_are_immutable() {
        assert!(fingerprinted_asset_path(
            "/newvolim-ui-1c70c46334b531b4_bg.wasm"
        ));
        assert!(fingerprinted_asset_path("/style-862a990241bbc088.css"));
        assert!(!fingerprinted_asset_path("/index.html"));
        assert!(!fingerprinted_asset_path("/scene-webgpu.js"));
        assert!(!fingerprinted_asset_path("/v1/datasets"));
        assert!(!fingerprinted_asset_path(
            "/v1/models/checkpoint-0123456789abcdef.bin"
        ));
        assert!(!fingerprinted_asset_path("/image-deadbeef.png"));
    }

    #[test]
    fn source_chunk_concurrent_bytes_flag_defaults_to_4_gib_and_is_validated() {
        use clap::Parser;
        let args = super::Args::try_parse_from(["newvolim-server"]).unwrap();
        assert_eq!(args.source_chunk_concurrent_bytes, 4 << 30);
        let config = super::source_chunk_service_config(args.source_chunk_concurrent_bytes).unwrap();
        assert_eq!(config.maximum_concurrent_bytes, 4 << 30);

        let args = super::Args::try_parse_from([
            "newvolim-server",
            "--source-chunk-concurrent-bytes",
            "8589934592",
        ])
        .unwrap();
        assert_eq!(args.source_chunk_concurrent_bytes, 8 << 30);
        assert!(super::source_chunk_service_config(8 << 30).is_ok());

        let below = crate::render::source_chunks::MAX_CHARGE_PER_REQUEST - 1;
        assert!(super::source_chunk_service_config(below)
            .unwrap_err()
            .contains("--source-chunk-concurrent-bytes"));
    }
}
