// rust-refactor: test-only
use crate::annotation_store::interchange::qupath_geojson;
use crate::catalog::{
    identity_index::CatalogIdentityIndex,
    model::{is_dataset_name, NgffNodeClassifier, NgffNodeKind},
};
use crate::http::limits::MAX_ZARR_ASSET_BYTES;
use crate::render::context::REQUEST_VIEW_SCOPE;
use crate::render::frame::service::render_volume_frame;
use crate::rust_semantic::RustFacts;
use crate::{
    annotation_snapshot_store::AnnotationSnapshotStore,
    annotation_store::{layer::AnnotationLayer, owner::AnnotationStore},
    app_state::AppState,
    auth_store::AuthStore,
    bootstrap::app_router,
    catalog::{
        self,
        coordinator::CatalogScanCoordinator,
        directories::{catalog_directories, catalog_directory, validate_catalog_components},
        discovery::{
            build_incremental_registry, dataset_list_entries, discover_catalog_source,
            parse_dataset_registry, with_overlay_entries, zarr_asset_path,
        },
        index::CatalogIndex,
        lifecycle::scan::dataset_publication_changed,
        storage::move_catalog_paths,
    },
    catalog::{
        config::{CatalogSourceConfig, RegistryConfig},
        model::LiveCatalogSnapshot,
    },
    dataset::{
        annotations::routes::{
            add_annotation, annotation_dataset, create_annotation_layer, save_annotation_layer,
        },
        image_group::routes::restore_image_comparison,
        imaging::parse_profile_channels,
        scene::routes::{parse_focus_query, parse_orientation_query},
    },
    dataset::{DatasetAnnotationRouteState, DatasetImageGroupRouteState},
    dataset_identity,
    dataset_revision::zarr_metadata_revision,
    features::{self, store::FeatureStore},
    jobs::{
        repository::domain::JobOutputRoot,
        store::{
            config::{JobComputeProfile, JobStoreConfig, SegmentationModels, WorkflowExecutables},
            owner::JobStore,
        },
    },
    model_catalog::ModelCatalog,
    movie_store::MovieStore,
    physical_object_store,
    plates::{detail::plate_detail, model::PlateCatalog},
    render::{
        admission::{enqueue_render, request_crosshair, RenderRouteState},
        completion::RenderStageRelease,
        dispatcher::{
            model::{FrameAdmission, FrameJob, SessionId},
            pending::{
                PendingJobs, MAX_PENDING_SESSIONS, PENDING_SESSION_LIMIT_MESSAGE,
                SESSION_CLOSED_MESSAGE, SUPERSEDED_MESSAGE,
            },
            service::{close_render_session, render_dispatcher},
        },
        encoding::{FrameConvergence, RenderBackendIdentity, VolumeImageCodec},
        frame::{
            model::{
                FrameRenderFailureKind, FrameRenderRequest, FrameSceneAuthority, RenderOutput,
                RenderResult, VolumeRenderWork,
            },
            prepared_scene::PreparedSceneBuilder,
        },
        native::service::{PalaceNativeConfig, PalaceNativeService},
        routes::resolve_frame_dataset,
        validation::{dataset_xyz_extent, validate_frame_extent, validate_render_extent},
    },
    sam_mask_store::SamMaskStore,
    session_store::SessionStore,
    upload_store::UploadStore,
    views::store::ViewStore,
};
use axum::{
    extract::{FromRef, Path as AxumPath, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Json, Router,
};
use newvolim_api_contracts::endpoints;
use newvolim_io::LocalSourcePolicy;
use newvolim_portable::{
    render::{
        model::NativePortableDrawRequest, overlays::palace_annotation_primitives,
        payload::planned_scene_route_frame, transfer::ChannelStateInputExt,
    },
    session::LocalSession,
};
use newvolim_protocol::{
    AnnotationLayerCreateRequest, CatalogScanStatus, ChannelStateInput, DatasetList,
    DatasetListEntry, FrameRequest, FrameSocketRequest as SocketRequest, OperationPolicy,
    RenderView, VolumeRenderIntent,
};
use newvolim_render::overlay::MarkerSet;
use newvolim_scene::authoring::Annotation as QuPathAnnotation;
use palace_frame::render_local_zarr_with_camera_attachments;
use palace_frame::{CameraControls, FrameSize};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

#[test]
fn route_adapters_do_not_own_job_clear_or_catalog_publication_transactions() {
    let jobs = RustFacts::parse(include_str!("jobs/routes/operations.rs"));
    for forbidden in [
        "prepare_clear",
        "commit_prepared_clear",
        "abort_prepared_clear",
        "spawn_clear_completion",
    ] {
        assert!(
            !jobs.has_method_call(forbidden) && !jobs.has_function_call(forbidden),
            "job route adapter regained transaction step {forbidden}"
        );
    }

    let bootstrap = RustFacts::parse(include_str!("bootstrap.rs"));
    for forbidden in ["rescan_datasets_impl", "publish_catalog_path_transaction"] {
        assert!(
            !bootstrap.has_method_call(forbidden) && !bootstrap.has_function_call(forbidden),
            "bootstrap regained catalog transaction step {forbidden}"
        );
    }
}

#[test]
fn application_services_do_not_accept_transport_extractors_or_transport_errors() {
    let jobs = RustFacts::parse(include_str!("jobs/admission/service.rs"));
    for forbidden in ["Identity", "State", "Json", "CanonicalApiError"] {
        assert!(
            !jobs.impl_contains_type("JobAdmissionService", forbidden),
            "job admission service regained transport type {forbidden}"
        );
    }

    let catalog = RustFacts::parse(include_str!("catalog/application.rs"));
    for forbidden in ["State", "Json", "CanonicalApiError", "StatusCode"] {
        assert!(
            !catalog.impl_contains_type("CatalogPublisher", forbidden),
            "catalog service regained transport type {forbidden}"
        );
    }

    assert!(!catalog.struct_contains_type("CatalogPublisher", "AppState"));
    for forbidden in [
        "CanonicalApiError",
        "StatusCode",
        "create_catalog_directory_transaction",
        "move_catalog_datasets_transaction",
        "rescan_datasets_impl",
        "publish_catalog_path_transaction",
    ] {
        assert!(
            !catalog.impl_contains_type("CatalogPublisher", forbidden)
                && !catalog.impl_has_call("CatalogPublisher", forbidden),
            "catalog application boundary regained infrastructure dependency {forbidden}"
        );
    }
}

#[test]
fn non_job_dataset_paths_receive_only_dataset_coordination_capabilities() {
    let context = RustFacts::parse(include_str!("dataset/context.rs"));
    for owner in [
        "DatasetLabelRouteState",
        "DatasetGatingRouteState",
        "DatasetProofreadingRouteState",
        "DatasetSessionRouteState",
    ] {
        assert!(
            !context.struct_contains_type(owner, "JobStore"),
            "{owner} regained the complete JobStore"
        );
    }
    assert!(context.struct_contains_type("DatasetLabelRouteState", "DatasetReadLeaseService"));
    assert!(context.struct_contains_type("DatasetSessionRouteState", "DatasetReadLeaseService"));
    assert!(context.struct_contains_type("DatasetGatingRouteState", "DatasetChangePublisher"));
    assert!(context.struct_contains_type("DatasetProofreadingRouteState", "DatasetChangePublisher"));

    let render = RustFacts::parse(include_str!("render/admission.rs"));
    assert!(!render.struct_contains_type("RenderRouteState", "JobStore"));
    assert!(render.struct_contains_type("RenderRouteState", "DatasetReadLeaseService"));

    let proofreading = RustFacts::parse(include_str!("dataset/proofreading/application.rs"));
    assert!(!proofreading.struct_contains_type("ProofreadingService", "JobStore"));
    assert!(proofreading.struct_contains_type("ProofreadingService", "DatasetChangePublisher"));

    let job_store = RustFacts::parse(include_str!("jobs/store/owner.rs"));
    for forbidden in ["acquire_dataset_reads", "publish_dataset_change"] {
        assert!(
            !job_store.has_impl_method("JobStore", forbidden),
            "JobStore regained broad non-job capability {forbidden}"
        );
    }
}

#[test]
fn durable_projection_revision_never_uses_atomic_arithmetic() {
    let repository = RustFacts::parse(include_str!("jobs/repository/owner.rs"));
    let identifiers = repository.identifiers();
    for forbidden in ["fetch_add", "fetch_sub", "wrapping_add", "saturating_add"] {
        assert!(
            !identifiers.contains(forbidden),
            "durable projection revision regained unchecked arithmetic `{forbidden}`"
        );
    }
    assert!(repository.has_function_call("next_durable_revision"));
}

#[test]
fn render_extension_authority_is_captured_across_loading_planning_and_execution() {
    let features = RustFacts::parse(include_str!("features/store.rs"));
    assert!(features.struct_contains_type("FeatureStore", "RenderExtensions"));

    let admission = RustFacts::parse(include_str!("render/admission.rs"));
    assert!(admission.struct_contains_type("RenderRouteState", "RenderExtensions"));

    let frame = RustFacts::parse(include_str!("render/frame/model.rs"));
    assert!(frame.struct_contains_type("FrameSceneAuthority", "RenderExtensions"));
    assert!(frame.struct_contains_type("PreparedScientificScene", "RenderExtensions"));

    let loader = RustFacts::parse(include_str!("features/overlay_loader.rs"));
    assert!(loader.contains_type("RenderExtensions"));
    assert!(
        !loader.has_function_call("builtin"),
        "scientific overlay loading must use the injected host authority"
    );
}

#[test]
fn login_work_admission_is_injected_through_auth_route_state() {
    let state = RustFacts::parse(include_str!("app_state.rs"));
    assert!(state.struct_contains_type("AuthRouteState", "AuthenticationService"));
    assert!(state.struct_contains_type("AuthRouteState", "LoginWorkLimiter"));

    let auth_store = RustFacts::parse(include_str!("auth_store.rs"));
    assert!(auth_store.struct_contains_type("AuthStore", "LoginWorkLimiter"));

    let routes = RustFacts::parse(include_str!("views/auth.rs"));
    assert!(routes.has_method_call("try_acquire"));
    assert!(
        !routes.contains_type("OnceLock"),
        "authentication routes regained process-global login admission"
    );
}

#[test]
fn catalog_query_and_publication_authorities_are_separate_by_construction() {
    let query = RustFacts::parse(include_str!("catalog/service.rs"));
    assert!(query.has_struct("CatalogQuery"));
    for mutation in ["install", "publish", "rescan", "invalidate"] {
        assert!(
            !query.has_impl_method("CatalogQuery", mutation),
            "CatalogQuery regained mutation authority {mutation}"
        );
    }

    let application = RustFacts::parse(include_str!("catalog/application.rs"));
    assert!(application.has_struct("CatalogPublisher"));
    let query_routes = RustFacts::parse(include_str!("app_state.rs"));
    assert!(query_routes.struct_contains_type("CatalogQueryRouteState", "CatalogQuery"));
    assert!(!query_routes.struct_contains_type("CatalogQueryRouteState", "CatalogPublisher"));
}

#[test]
fn model_preview_urls_are_rendered_from_endpoint_contracts() {
    let source = include_str!("model_catalog.rs");
    assert!(!source.contains("\"/v1/models/"));
    assert!(source.contains("endpoints::ModelsPreviewArtifact"));
}

#[test]
fn transient_overlay_source_failure_makes_catalog_candidate_partial() {
    let unavailable = newvolim_io::SourcePolicyError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "mount unavailable",
    ));
    assert!(catalog::discovery::overlay_authorization_failure_is_partial(&unavailable));
    let partial_errors = vec!["overlay source unavailable".to_owned()];
    assert!(!crate::catalog::lifecycle::scan::catalog_candidate_is_installable(&partial_errors));
    assert!(
        !catalog::discovery::overlay_authorization_failure_is_partial(
            &newvolim_io::SourcePolicyError::NotAllowed("/outside".into())
        )
    );
}
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use tower::ServiceExt;

fn test_view_session(id: u128) -> newvolim_protocol::ViewSessionId {
    newvolim_protocol::ViewSessionId::from_server_token(format!(
        "00000000-0000-0000-0000-{id:012x}"
    ))
    .unwrap()
}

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
    let (datasets, overlays, plates, _, partial_errors, _) =
        build_incremental_registry(&config, true).unwrap();
    assert!(partial_errors.is_empty());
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
    let extensions = features.render_extensions();
    let prepared = PreparedSceneBuilder {
        sessions: &sessions,
        annotations: &annotations,
        annotation_roots: &HashMap::new(),
        features: &features,
        extensions: &extensions,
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
    let open = |scope: u128| {
        let scope = newvolim_protocol::ViewSessionId::from_server_token(format!(
            "00000000-0000-0000-0000-{scope:012x}"
        ))
        .unwrap();
        REQUEST_VIEW_SCOPE.sync_scope(Some(scope), || {
            store
                .add_layer("A", &root, "B", &root, &revision, "moving")
                .unwrap();
            store.clone()
        })
    };
    let first = open(1);
    let second = open(2);
    let before = first.session_for("A", &root).unwrap();
    let pose = newvolim_protocol::RigidPlacement::new([0.5, 0.5, 0.5, 0.5], [7., 8., 9.]).unwrap();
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
    let dataset = dataset_identity::stable_dataset_id(&root).unwrap();
    let store = SessionStore::default();
    store
        .revisions
        .lock()
        .unwrap()
        .insert(dataset.as_str().to_owned(), "known-content".into());
    let revision = REQUEST_VIEW_SCOPE.sync_scope(Some(test_view_session(1)), || {
        store.revision_for(dataset.as_str(), &root)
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
    REQUEST_VIEW_SCOPE.sync_scope(Some(test_view_session(1)), || {
        store.session_for("image", &old).unwrap();
    });
    let dataset = dataset_identity::stable_dataset_id(&old).unwrap();
    let session_key = format!("{}\0{dataset}", test_view_session(1).as_str());
    assert!(store.sessions.lock().unwrap().contains_key(&session_key));
    let (removed, _) = store.evict_dataset(dataset.as_str(), &replacement).unwrap();
    assert_eq!(removed, 1);
    assert!(!store.sessions.lock().unwrap().contains_key(&session_key));
}

#[test]
fn publication_gate_serializes_session_installation_with_versioned_eviction() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("image.zarr");
    write_placement_test_store(&root, 1, 1, [1.; 3]);
    let store = SessionStore::default();
    REQUEST_VIEW_SCOPE.sync_scope(Some(test_view_session(1)), || {
        store.session_for("image", &root).unwrap();
    });
    let dataset = dataset_identity::stable_dataset_id(&root).unwrap();
    let before = store.dataset_versions.version(dataset.as_str()).unwrap();
    let gate = store.publication_gate(dataset.as_str()).unwrap();
    let held = gate.lock().unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let worker_store = store.clone();
    let worker_root = root.clone();
    let worker_dataset = dataset.clone();
    let worker = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        worker_store
            .evict_dataset(worker_dataset.as_str(), &worker_root)
            .unwrap()
    });
    started_rx.recv().unwrap();
    assert_eq!(
        store.dataset_versions.version(dataset.as_str()).unwrap(),
        before,
        "publication cannot advance while an insertion claim owns the gate"
    );
    drop(held);
    let (removed, after) = worker.join().unwrap();
    assert_eq!(removed, 1);
    assert!(after.0 > before.0);
    assert!(store.sessions.lock().unwrap().is_empty());
    assert!(!store
        .revisions
        .lock()
        .unwrap()
        .contains_key(dataset.as_str()));
    let republished = store.revision_for(dataset.as_str(), &root).unwrap();
    assert!(
        republished.starts_with(&format!("dataset-v{};", after.0)),
        "a post-eviction lookup must compute under the new publication"
    );
}

#[test]
fn session_reuse_proves_the_current_publication_revision() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("image.zarr");
    write_placement_test_store(&root, 1, 1, [1.; 3]);
    let store = SessionStore::default();
    let first = REQUEST_VIEW_SCOPE.sync_scope(Some(test_view_session(1)), || {
        store.session_for("image", &root).unwrap()
    });
    let first_revision = first.layer_channels()[0].source_revision.clone();
    let dataset = dataset_identity::stable_dataset_id(&root).unwrap();
    store.dataset_versions.bump(dataset.as_str()).unwrap();
    store.revisions.lock().unwrap().remove(dataset.as_str());
    let second = REQUEST_VIEW_SCOPE.sync_scope(Some(test_view_session(1)), || {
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
    };
    let ra = state.sessions.revision_for("A", &a).unwrap();
    let rb = state.sessions.revision_for("B", &b).unwrap();
    let pose = newvolim_protocol::RigidPlacement::new([0.5; 4], [7., 8., 9.]).unwrap();
    let mut snapshot:newvolim_protocol::ViewerSnapshot=serde_json::from_value(serde_json::json!({"schemaVersion":2,"scene":{"camera":{"orientation":[0,0,0,1],"focusXyz":[4,4,2],"zoom":1,"projection":"orthographic"},"timepoint":0,"channels":[],"layers":[]},"imageInstances":[{"instanceId":"primary","datasetId":"A","sourceRevision":ra,"visible":true,"translationXyz":[0,0,0],"placement":newvolim_protocol::RigidPlacement::IDENTITY},{"instanceId":"moving","datasetId":"B","sourceRevision":rb,"visible":true,"translationXyz":[0,0,0],"placement":pose}]})).unwrap();
    // Browser routes keep a display alias while saved instances carry canonical IDs.
    snapshot.image_instances[0].dataset_id =
        dataset_identity::stable_dataset_id(&a).unwrap().to_string();
    let restored = restore_image_comparison(
        State(DatasetImageGroupRouteState::from_ref(&state)),
        AxumPath(endpoints::DatasetPath {
            dataset: "A".into(),
        }),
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
    let rejected = restore_image_comparison(
        State(DatasetImageGroupRouteState::from_ref(&state)),
        AxumPath(endpoints::DatasetPath {
            dataset: "A".into(),
        }),
        Json(snapshot),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(rejected.into_parts().0, StatusCode::CONFLICT);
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

/// Restoring the same view again (a reload or another tab of this browser's view scope) keeps every
/// unchanged instance's layer, so chunk requests planned against the stack before the restore stay valid.
/// Before the fix every restore renumbered the layers and such requests failed with
/// "chunk source instance is absent".
#[tokio::test]
async fn restoring_the_same_view_again_keeps_layer_ids_and_chunk_plans_valid() {
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("a.zarr");
    let b = temp.path().join("b.zarr");
    let c = temp.path().join("c.zarr");
    write_placement_test_store(&a, 1, 1, [1., 2., 3.]);
    write_placement_test_store(&b, 1, 1, [2., 3., 4.]);
    write_placement_test_store(&c, 1, 1, [2., 3., 4.]);
    let mut state = content_chunk_test_state(temp.path());
    state.catalog = test_catalog(
        HashMap::from([("A".into(), a.clone()), ("B".into(), b.clone()), ("C".into(), c.clone())]),
        HashMap::new(),
    );
    state.sessions = SessionStore::default();
    let ra = state.sessions.revision_for("A", &a).unwrap();
    let rb = state.sessions.revision_for("B", &b).unwrap();
    let rc = state.sessions.revision_for("C", &c).unwrap();
    let pose = newvolim_protocol::RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [7., 8., 9.]).unwrap();
    let mut snapshot: newvolim_protocol::ViewerSnapshot = serde_json::from_value(serde_json::json!({"schemaVersion":2,
        "scene":{"camera":{"orientation":[0,0,0,1],"focusXyz":[4,4,2],"zoom":1,"projection":"orthographic"},"timepoint":0,"channels":[],"layers":[]},
        "imageInstances":[
            {"instanceId":"primary","datasetId":"A","sourceRevision":ra,"visible":true,"translationXyz":[0,0,0],"placement":newvolim_protocol::RigidPlacement::IDENTITY},
            {"instanceId":"p_b","datasetId":"B","sourceRevision":rb,"visible":true,"translationXyz":[0,0,0],"placement":pose},
            {"instanceId":"p_c","datasetId":"C","sourceRevision":rc,"visible":true,"translationXyz":[0,0,0],"placement":pose}]})).unwrap();
    snapshot.image_instances[0].dataset_id = dataset_identity::stable_dataset_id(&a).unwrap().to_string();
    let restore = |snapshot: newvolim_protocol::ViewerSnapshot| {
        let state = DatasetImageGroupRouteState::from_ref(&state);
        async move {
            restore_image_comparison(State(state), AxumPath(endpoints::DatasetPath { dataset: "A".into() }), Json(snapshot))
                .await
                .unwrap()
                .0
        }
    };
    let ids = |layers: &[newvolim_protocol::LayerChannelSummary]| layers.iter().map(|l| (l.instance_id.clone(), l.layer_id)).collect::<Vec<_>>();
    let first = restore(snapshot.clone()).await;
    // A chunk plan made against the first stack.
    let b_layer = first.iter().find(|l| l.instance_id == "p_b").unwrap().layer_id;
    let session = state.sessions.session_for("A", &a).unwrap();
    let selector = crate::render::source_chunks::SourceSelector {
        layer_id: b_layer,
        source: session.source_identity(newvolim_scene::LayerId(b_layer), 0).unwrap(),
        level: 0,
        source_index: 0,
    };
    // The same view again: the same layers, and the old plan still resolves.
    let second = restore(snapshot.clone()).await;
    assert_eq!(ids(&second), ids(&first));
    let mut session = state.sessions.session_for("A", &a).unwrap();
    crate::render::source_chunks::prepare(&mut session, &selector).unwrap();
    // A moved instance keeps its layer and takes the new placement.
    let moved = newvolim_protocol::RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [1., 2., 3.]).unwrap();
    snapshot.image_instances[1].placement = Some(moved);
    let third = restore(snapshot.clone()).await;
    assert_eq!(ids(&third), ids(&first));
    assert_eq!(third.iter().find(|l| l.instance_id == "p_b").unwrap().transform.placement, moved);
    // An instance the view no longer has is removed; the remaining ones keep their layers and order.
    let without_c = {
        let mut s = snapshot.clone();
        s.image_instances.truncate(2);
        s
    };
    let fourth = restore(without_c).await;
    assert_eq!(ids(&fourth), ids(&first)[..2].to_vec());
    let mut session = state.sessions.session_for("A", &a).unwrap();
    crate::render::source_chunks::prepare(&mut session, &selector).unwrap();
    // Instances in a different order keep their layers and take the new order.
    let mut reordered = snapshot.clone();
    reordered.image_instances.swap(1, 2);
    let fifth = restore(reordered).await;
    let c_layer = fifth.iter().find(|l| l.instance_id == "p_c").unwrap().layer_id;
    assert_eq!(fifth.iter().map(|l| l.instance_id.as_str()).collect::<Vec<_>>(), ["primary", "p_c", "p_b"]);
    assert_eq!(fifth.iter().find(|l| l.instance_id == "p_b").unwrap().layer_id, b_layer);
    assert_ne!(c_layer, first.iter().find(|l| l.instance_id == "p_c").unwrap().layer_id, "p_c was removed before, so it is new");
}

fn test_services() -> (JobStore, AuthStore) {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "rozt-server-test-services-{}-{serial}",
        std::process::id()
    ));
    let jobs = crate::jobs::store::open_job_store(JobStoreConfig {
        root: root.join("jobs"),
        compute: JobComputeProfile {
            maximum_memory_per_node: 128 * 1024 * 1024,
            cpus_per_node: 1,
            gpus_per_node: 0,
            gpu_kind: None,
            wall_time_seconds: 3_600,
            scratch_bytes: 0,
            local_concurrency: 1,
            local_total_memory: 128 * 1024 * 1024,
            local_gpu_capacity: 0,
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
            bead: None,
            search: None,
            runner: None,
        },
        output_roots: Vec::new(),
    })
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

#[test]
fn socket_completion_policy_only_accepts_the_active_generation() {
    assert!(crate::render::socket_state::socket_completion_is_active(
        7, 7
    ));
    assert!(!crate::render::socket_state::socket_completion_is_active(
        6, 7
    ));
    assert!(!crate::render::socket_state::socket_completion_is_active(
        8, 7
    ));
}

#[test]
fn scheduler_session_authority_keeps_http_views_and_sockets_disjoint() {
    assert_ne!(
        SessionId::View(
            17,
            newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            newvolim_protocol::RenderStreamId::pane(0)
        ),
        SessionId::Socket(17)
    );
    assert_ne!(
        SessionId::View(
            17,
            newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            newvolim_protocol::RenderStreamId::pane(0)
        ),
        SessionId::View(
            17,
            newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            newvolim_protocol::RenderStreamId::pane(1)
        )
    );
}

fn test_job_with_work(
    session_id: u64,
    render_work: VolumeRenderWork,
    response: oneshot::Sender<RenderResult>,
) -> FrameJob {
    let features = FeatureStore::default();
    let extensions = features.render_extensions();
    FrameJob {
        admission: FrameAdmission {
            admitted_at: Instant::now(),
            request_generation: session_id,
            session_id: SessionId::Socket(session_id),
            response,
        },
        scene: FrameSceneAuthority {
            session_prepare_ms: 0.0,
            captured_session: None,
            source_read_leases: Arc::new(Vec::new()),
            prepared_scene: None,
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            annotation_roots: HashMap::new(),
            features,
            extensions,
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            instance_overlays: Vec::new(),
            movie_scene: None,
            root: PathBuf::from("/tmp/test.ome.zarr"),
            feature_root: PathBuf::from("/tmp/test.ome.zarr"),
        },
        request: FrameRenderRequest {
            size: FrameSize::new(1, 1).unwrap(),
            controls: CameraControls::default(),
            render_work,
            wants_depth: false,
            lossy_interactive: false,
            interactive_quality: 0,
            view: RenderView::Volume,
            crosshair: None,
            slice_zooms: [1.0; 3],
        },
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

/// The page dispatches the current client-side scene plan with the documented bindings.
#[test]
fn webview_dispatches_the_browser_scene_with_the_documented_bindings() {
    let source = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/scene-webgpu.js"),
    )
    .unwrap();
    let start = source.find("async function dispatch(").unwrap();
    let body = &source[start..];
    let body = &body[..body.find("async function present(").unwrap_or(body.len())];
    // The page fetches a fitted camera plan and chunks, then expands the rays locally.
    let transport = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/src/transport/mod.rs"),
    )
    .unwrap();
    assert!(transport.contains("/portable/chunks"));
    let renderer = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../newvolim-ui/src/app/session_render.rs"),
    )
    .unwrap();
    assert!(renderer.contains("ScenePlanRequest"));
    assert!(renderer.contains("ray_words_for_plan(&plan)"));
    assert!(!renderer.contains("scene_rays_url("));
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
    assert_eq!(rendered.backend, RenderBackendIdentity::PortableDemand);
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
    let (_plan, frame) = planned_scene_route_frame(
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
        &MarkerSet::default(),
        true,
        true,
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
    assert_eq!(rendered.backend, RenderBackendIdentity::VulkanFallback);
    assert!(rendered.ray_distance_pfm.is_some());
}

#[test]
#[ignore = "requires local Vulkan"]
#[cfg(feature = "renderer-native")]
fn native_palace_route_keeps_annotations_and_object_markers() {
    use newvolim_render::overlay::{MarkerLayerStats, MarkerPoint, MaskVolume};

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
    assert_eq!(baseline.backend, RenderBackendIdentity::PalaceVulkan);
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
    assert_eq!(
        annotation_frame.backend,
        RenderBackendIdentity::PalaceVulkan
    );
    assert!(annotation_frame.native_timings.is_some());

    let marker_camera =
        newvolim_portable::render::overlays::session_marker_camera(&session, controls).unwrap();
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
    assert_eq!(marker_frame.backend, RenderBackendIdentity::PalaceVulkan);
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
    assert_eq!(mask_frame.backend, RenderBackendIdentity::PalaceVulkan);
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
        .add_portable_image_layer_with_identity(&moving_root, "moving".into(), "moving-r1".into())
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
    assert_eq!(placed_frame.backend, RenderBackendIdentity::PalaceVulkan);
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
            if frame.convergence == FrameConvergence::Final {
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
        assert_eq!(frame.backend, RenderBackendIdentity::PalaceVulkan);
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
    assert_eq!(aligned_frame.backend, RenderBackendIdentity::PalaceVulkan);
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
    assert_eq!(
        independently_placed_frame.backend,
        RenderBackendIdentity::PalaceVulkan
    );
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

/// Opt-in release benchmark for allocation traffic on a camera-only warm frame. Run with:
///
/// `cargo test --release -p newvolim-server --features allocation-profiling \
/// native_warm_camera_frame_attributes_allocations -- --ignored --exact --nocapture \
/// --test-threads=1`
#[cfg(feature = "allocation-profiling")]
#[test]
#[ignore = "requires local Vulkan and the opt-in allocation profiler"]
#[cfg(feature = "renderer-native")]
fn native_warm_camera_frame_attributes_allocations() {
    use crate::render::{
        allocation_probe::{AllocationPhase, AllocationProfile},
        encoding::palace_native_scalar_request,
        frame::service::render_prepared_volume_frame,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("native-allocation-profile.zarr");
    write_placement_test_store(&root, 1, 1, [1., 2., 3.]);
    let store = SessionStore::default();
    let session = store.session_for("allocation-profile", &root).unwrap();
    let native = palace_native_scalar_request(&session).expect("fixture stays on native route");
    let root_identity = native.root.clone();
    let transfer_identity = native.transfers.clone();
    let extensions = std::sync::Arc::new(newvolim_render::RenderExtensions::builtin().clone());
    let prepared = crate::render::frame::model::PreparedScientificScene {
        session: Some(session.clone()),
        markers: std::sync::Arc::new(MarkerSet::default()),
        extensions,
        render_plans: Some([false, true].map(|wants_depth| {
            newvolim_portable::render::payload::scene_render_plan(
                &session,
                &MarkerSet::default(),
                wants_depth,
                true,
                true,
            )
        })),
        native_volume: Some(native.clone()),
        native_masks: std::sync::Arc::from([]),
    };
    let service = PalaceNativeService::start(PalaceNativeConfig::default()).unwrap();
    let size = FrameSize::new(128, 96).unwrap();
    let render = |controls| {
        let mut stage = RenderStageRelease::detached();
        render_prepared_volume_frame(
            &prepared,
            &root,
            size,
            controls,
            Some(&service),
            VolumeRenderIntent::Settled,
            false,
            VolumeImageCodec::LosslessWebp,
            &mut stage,
        )
        .unwrap()
    };

    let cold = render(CameraControls::default());
    assert_eq!(cold.backend, RenderBackendIdentity::PalaceVulkan);
    let counters_before = service.revision_counters(native.transfers.as_ref(), &[], None);
    let before = AllocationProfile::snapshot();
    let warm = render(
        CameraControls {
            orientation: Some([0.0, 0.087_155_74, 0.0, 0.996_194_7]),
            ..CameraControls::default()
        }
        .validate()
        .unwrap(),
    );
    let profile = AllocationProfile::snapshot().since(before);
    let counters_after = service.revision_counters(native.transfers.as_ref(), &[], None);
    let timings = warm.native_timings.expect("native timings");
    eprintln!(
        "warm camera allocation profile: {profile}; source={:.3} ms graph={:.3} ms GPU/readback={:.3} ms encode={:.3} ms; Palace revision counters {counters_before:?} -> {counters_after:?}",
        timings.source_ms,
        timings.frame_graph_ms,
        timings.resolve_readback_ms,
        warm.encode_ms,
    );

    assert!(
        timings.source_cache_hit,
        "warm camera reopened source metadata"
    );
    assert_eq!(
        counters_after.metadata_reads, counters_before.metadata_reads,
        "camera-only render performed a source metadata read"
    );
    assert_eq!(
        counters_after.content_uploads, counters_before.content_uploads,
        "settled tiny-volume camera render re-uploaded immutable content"
    );
    assert_eq!(
        counters_after.content_upload_bytes, counters_before.content_upload_bytes,
        "settled tiny-volume camera render copied immutable content bytes"
    );
    assert_eq!(
        profile.phase(AllocationPhase::ScenePrepare).calls,
        0,
        "camera-only request rematerialized scientific scene state"
    );
    assert_eq!(
        profile.phase(AllocationPhase::Plan).calls,
        0,
        "camera-only request allocated while selecting its already-admitted renderer"
    );
    assert_eq!(
        profile.phase(AllocationPhase::OverlayPrepare).calls,
        0,
        "empty immutable overlay state expanded on the warm camera path"
    );
    assert!(
        std::sync::Arc::ptr_eq(&native.root, &root_identity)
            && std::sync::Arc::ptr_eq(&native.transfers, &transfer_identity),
        "camera-only request replaced its immutable source recipe"
    );
}

#[test]
fn fixture_volume_response_carries_the_paired_palace_depth_attachment() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let size = FrameSize::new(32, 24).unwrap();
    let attachments =
        render_local_zarr_with_camera_attachments(root, size, CameraControls::default()).unwrap();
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
        render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
        focus_xyz: None,
        dataset: "cells3d".to_owned(),
        render_stream: newvolim_protocol::RenderStreamId::VOLUME,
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
        interactive_quality: 0,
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
    assert!(request_crosshair(&request(RenderView::Orthogonal, Some(5), None, Some(7))).is_err());
    assert!(request_crosshair(&request(RenderView::Volume, Some(5), Some(6), Some(7))).is_err());
}

#[tokio::test]
async fn newest_pending_request_replaces_only_its_own_session() {
    let (first_sender, first_receiver) = oneshot::channel();
    let (same_session_sender, _same_session_receiver) = oneshot::channel();
    let (other_session_sender, mut other_session_receiver) = oneshot::channel();
    let mut pending = PendingJobs::default();
    pending.admit(test_job(3, first_sender));
    pending.admit(test_job(4, other_session_sender));

    pending.admit(test_job(3, same_session_sender));

    assert!(matches!(
        first_receiver.await.unwrap(),
        Err(error) if error.kind == FrameRenderFailureKind::Conflict
            && error.message == SUPERSEDED_MESSAGE
    ));
    assert!(other_session_receiver.try_recv().is_err());
    assert_eq!(
        pending.order,
        VecDeque::from([SessionId::Socket(3), SessionId::Socket(4)])
    );
    assert_eq!(
        pending.take_next().unwrap().session_id(),
        SessionId::Socket(3)
    );
    assert_eq!(
        pending.take_next().unwrap().session_id(),
        SessionId::Socket(4)
    );
}

#[tokio::test]
async fn cancelling_a_superseded_waiter_drops_only_its_pending_job() {
    let (cancelled_sender, cancelled_receiver) = oneshot::channel();
    let (other_sender, mut other_receiver) = oneshot::channel();
    let mut pending = PendingJobs::default();
    pending.admit(test_job(3, cancelled_sender));
    pending.admit(test_job(4, other_sender));

    pending.cancel(SessionId::Socket(3));

    assert!(matches!(
        cancelled_receiver.await.unwrap(),
        Err(error) if error.kind == FrameRenderFailureKind::Conflict
            && error.message == SUPERSEDED_MESSAGE
    ));
    assert!(other_receiver.try_recv().is_err());
    assert_eq!(pending.order, VecDeque::from([SessionId::Socket(4)]));
}

#[tokio::test]
async fn pending_admission_uses_camera_generation_not_task_arrival_order() {
    let mut pending = PendingJobs::default();
    let (new_sender, _new_receiver) = oneshot::channel();
    let mut newer = test_job(7, new_sender);
    newer.admission.request_generation = 20;
    pending.admit(newer);

    let (old_sender, old_receiver) = oneshot::channel();
    let mut older = test_job(7, old_sender);
    older.admission.request_generation = 2;
    pending.admit(older);

    assert!(matches!(
        old_receiver.await.unwrap(),
        Err(error) if error.kind == FrameRenderFailureKind::Conflict
            && error.message == SUPERSEDED_MESSAGE
    ));
    assert_eq!(
        pending.take_next().unwrap().request_generation(),
        20,
        "late scene preparation must not replace a newer camera"
    );
}

#[tokio::test]
async fn closing_render_session_prunes_pending_work_explicitly() {
    let (sender, receiver) = oneshot::channel();
    let mut pending = PendingJobs::default();
    pending.admit(test_job(42, sender));
    let mut latest = HashMap::from([(SessionId::Socket(42), 17), (SessionId::Socket(7), 3)]);
    close_render_session(&mut latest, &mut pending, SessionId::Socket(42));
    assert_eq!(latest, HashMap::from([(SessionId::Socket(7), 3)]));
    assert!(pending.by_session.is_empty());
    assert!(pending.order.is_empty());
    assert!(matches!(
        receiver.await.unwrap(),
        Err(error) if error.kind == FrameRenderFailureKind::Unavailable
            && error.message == SESSION_CLOSED_MESSAGE
    ));
}

#[tokio::test]
async fn pending_interaction_outranks_settled_work_and_refinement_cannot_replace_it() {
    let mut pending = PendingJobs::default();
    let (settled_sender, _settled_receiver) = oneshot::channel();
    pending.admit(test_job(1, settled_sender));

    let (rejected_refine_sender, rejected_refine_receiver) = oneshot::channel();
    pending.admit(test_job_with_work(
        1,
        VolumeRenderWork::Refine,
        rejected_refine_sender,
    ));
    assert!(matches!(
        rejected_refine_receiver.await.unwrap(),
        Err(error) if error.kind == FrameRenderFailureKind::Conflict
            && error.message == SUPERSEDED_MESSAGE
    ));

    let (refine_sender, _refine_receiver) = oneshot::channel();
    pending.admit(test_job_with_work(
        2,
        VolumeRenderWork::Refine,
        refine_sender,
    ));
    let (interactive_sender, _interactive_receiver) = oneshot::channel();
    pending.admit(test_job_with_work(
        3,
        VolumeRenderWork::Present(VolumeRenderIntent::Interactive),
        interactive_sender,
    ));

    assert_eq!(
        pending.take_next().unwrap().session_id(),
        SessionId::Socket(3)
    );
    assert_eq!(
        pending.take_next().unwrap().session_id(),
        SessionId::Socket(1)
    );
    assert_eq!(
        pending.take_next().unwrap().session_id(),
        SessionId::Socket(2)
    );
}

#[tokio::test]
async fn pending_session_bound_rejects_a_new_session_without_evicting_another() {
    let mut pending = PendingJobs::default();
    for session_id in 0..MAX_PENDING_SESSIONS as u64 {
        let (sender, _receiver) = oneshot::channel();
        pending.admit(test_job(session_id, sender));
    }
    let (sender, receiver) = oneshot::channel();
    pending.admit(test_job(99, sender));

    assert!(matches!(
        receiver.await.unwrap(),
        Err(error) if error.kind == FrameRenderFailureKind::Capacity
            && error.message == PENDING_SESSION_LIMIT_MESSAGE
    ));
    assert_eq!(pending.by_session.len(), MAX_PENDING_SESSIONS);
    assert!(!pending.by_session.contains_key(&SessionId::Socket(99)));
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
        resolve_frame_dataset(&datasets, "missing")
            .unwrap_err()
            .into_parts()
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        resolve_frame_dataset(&datasets, "../cells3d")
            .unwrap_err()
            .into_parts()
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
        partial: false,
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
        dataset_id: newvolim_protocol::CanonicalDatasetId::new("ds_image".into()).unwrap(),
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
    std::fs::create_dir_all(root.path().join("project/incomplete.ome.zarr/0/internal")).unwrap();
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
fn catalog_directory_names_are_literal_navigation_components() {
    let root = tempfile::tempdir().unwrap();
    let names = [
        "Consecutive discs",
        "Discs adjacent to each other (divided)",
        "literal%20name",
        "literal name",
        "tissué 胰腺",
    ];
    for name in names {
        std::fs::create_dir(root.path().join(name)).unwrap();
    }
    let directories = catalog_directories(root.path()).unwrap();
    assert_eq!(directories.len(), names.len());
    for name in names {
        let components = vec![name.to_owned()];
        assert!(directories.contains(&components), "missing literal {name:?}");
        assert_eq!(
            catalog_directory(root.path(), &components).unwrap(),
            root.path().join(name).canonicalize().unwrap()
        );
    }
    assert!(!directories.contains(&vec!["Consecutive%20discs".into()]));
}

#[cfg(unix)]
#[test]
fn catalog_directory_navigation_does_not_alias_non_utf8_names() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(std::ffi::OsStr::from_bytes(b"sample-\xFF")))
        .unwrap();
    std::fs::create_dir(root.path().join("sample-%FF")).unwrap();
    let directories = catalog_directories(root.path()).unwrap();
    assert_eq!(directories, vec![vec!["sample-%FF".to_owned()]]);
    assert_eq!(
        catalog_directory(root.path(), &directories[0]).unwrap(),
        root.path().join("sample-%FF").canonicalize().unwrap()
    );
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

#[cfg(unix)]
#[test]
fn non_utf8_catalog_names_have_distinct_stable_identities() {
    use std::os::unix::ffi::OsStrExt;
    let left = std::ffi::OsStr::from_bytes(b"sample-\xFE.ome.zarr");
    let right = std::ffi::OsStr::from_bytes(b"sample-\xFF.ome.zarr");
    let left = catalog::discovery::os_catalog_identity(left);
    let right = catalog::discovery::os_catalog_identity(right);
    assert_ne!(left, right);
    assert_eq!(left, "sample-%FE.ome.zarr");
    assert_eq!(right, "sample-%FF.ome.zarr");
}

#[test]
fn failed_catalog_source_is_surfaced_as_a_partial_scan() {
    let root = tempfile::tempdir().unwrap();
    let fallback = root.path().join("fallback.ome.zarr");
    std::fs::create_dir(&fallback).unwrap();
    let policy = LocalSourcePolicy::new([root.path().to_owned()]).unwrap();
    let config = RegistryConfig {
        explicit: vec![format!("fallback={}", fallback.display())],
        sources: vec![CatalogSourceConfig {
            id: "offline".into(),
            display_name: "Offline source".into(),
            root: Some(root.path().join("missing")),
            writable: false,
        }],
        policy,
        ..Default::default()
    };
    let (datasets, _, _, _, partial_errors, _) = build_incremental_registry(&config, true).unwrap();
    assert!(datasets.contains_key("fallback"));
    assert_eq!(partial_errors.len(), 1);
    assert!(partial_errors[0].contains("Offline source"));
    assert!(!crate::catalog::lifecycle::scan::catalog_candidate_is_installable(&partial_errors));
    assert!(crate::catalog::lifecycle::scan::catalog_candidate_is_installable(&[]));
}

#[cfg(unix)]
#[test]
fn unreadable_folder_is_skipped_without_failing_its_source() {
    // Another user's private folder (mode 0700, not ours) inside a catalog source made every rescan of
    // the whole source fail ("configure at least one --dataset or catalog source").
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let image = |path: &std::path::Path| {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join(".zattrs"), r#"{"multiscales":[{"datasets":[{"path":"0"}]}]}"#).unwrap();
    };
    image(&root_path.join("lab/new_layer.ome.zarr"));
    image(&root_path.join("other/kept.ome.zarr"));
    let private = root_path.join("other/private");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&private).is_ok() {
        // Running as root: permissions are not enforced, nothing to test.
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let config = RegistryConfig {
        sources: vec![CatalogSourceConfig {
            id: "teresa".into(),
            display_name: "Teresa".into(),
            root: Some(root_path.clone()),
            writable: false,
        }],
        policy: LocalSourcePolicy::new([root_path.clone()]).unwrap(),
        ..Default::default()
    };
    let result = build_incremental_registry(&config, true);
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (datasets, _, _, _, partial_errors, unreadable) = result.unwrap();
    assert!(partial_errors.is_empty(), "{partial_errors:?}");
    assert_eq!(datasets.len(), 2, "both readable images are catalogued: {datasets:?}");
    assert_eq!(unreadable.len(), 1);
    assert_eq!(unreadable[0].0, private);
    // Entries the catalog had below the unreadable folder are kept; others are not resurrected.
    let mut current = datasets.clone();
    let previous = std::collections::HashMap::from([
        ("hidden".to_owned(), private.join("old.ome.zarr")),
        ("deleted".to_owned(), root_path.join("lab/gone.ome.zarr")),
    ]);
    crate::catalog::lifecycle::scan::retain_unreadable_entries(&mut current, &previous, &unreadable);
    assert!(current.contains_key("hidden"));
    assert!(!current.contains_key("deleted"));
    assert!(crate::catalog::lifecycle::scan::unreadable_note(&unreadable).contains("other/private"));
}

#[test]
fn a_source_that_fails_entirely_is_a_partial_scan_not_a_configuration_error() {
    let root = tempfile::tempdir().unwrap();
    let config = RegistryConfig {
        sources: vec![CatalogSourceConfig {
            id: "offline".into(),
            display_name: "Offline".into(),
            root: Some(root.path().join("missing")),
            writable: false,
        }],
        policy: LocalSourcePolicy::new([root.path().to_owned()]).unwrap(),
        ..Default::default()
    };
    let (datasets, _, _, _, partial_errors, _) = build_incremental_registry(&config, true).unwrap();
    assert!(datasets.is_empty());
    assert_eq!(partial_errors.len(), 1);
}

#[cfg(unix)]
#[test]
fn catalog_move_journal_recovers_a_prepared_partial_move() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.ome.zarr");
    let target = root.path().join("nested/source.ome.zarr");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let (journal_path, _journal) = crate::catalog::storage::prepare_catalog_move(
        root.path(),
        &[(source.clone(), target.clone())],
    )
    .unwrap();
    crate::catalog::storage::recover_catalog_moves(root.path()).unwrap();
    assert!(!source.exists());
    assert!(target.is_dir());
    let journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(journal_path).unwrap()).unwrap();
    assert_eq!(journal["phase"], "DiskCommitted");
}

#[cfg(unix)]
#[test]
fn catalog_move_journal_directory_cannot_be_redirected_by_symlink() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), root.path().join(".rozt-catalog-moves")).unwrap();
    let source = root.path().join("source.ome.zarr");
    let target = root.path().join("target.ome.zarr");
    std::fs::create_dir(&source).unwrap();
    let error = crate::catalog::storage::prepare_catalog_move(root.path(), &[(source, target)])
        .expect_err("journal capability must reject a symlinked journal directory");
    assert!(
        error.contains("symbolic links are forbidden") || error.contains("not a real directory")
    );
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn publication_collision_proof_covers_nested_images_and_overlays() {
    let current_datasets = HashMap::from([
        ("top".into(), PathBuf::from("/catalog/top")),
        ("nested".into(), PathBuf::from("/unrelated/nested")),
    ]);
    let current_overlays = HashMap::from([("overlay".into(), PathBuf::from("/unrelated/overlay"))]);
    let proposed_datasets = BTreeMap::from([
        ("top".into(), PathBuf::from("/catalog/top")),
        ("nested".into(), PathBuf::from("/publication/nested")),
        ("overlay".into(), PathBuf::from("/publication/image")),
    ]);
    let proposed_overlays =
        BTreeMap::from([("overlay".into(), PathBuf::from("/publication/overlay"))]);
    assert!(
        crate::catalog::lifecycle::publication::validate_publication_identities(
            &current_datasets,
            &current_overlays,
            &proposed_datasets,
            &proposed_overlays,
        )
        .is_err()
    );
}

#[test]
fn prepared_clear_without_tombstone_authority_remains_visible_for_coordinator_abort() {
    let (jobs, _auth) = test_services();
    let application =
        crate::jobs::application::store_service::JobApplicationStore::new(jobs.clone());
    let clear_id = uuid::Uuid::new_v4().to_string();
    application
        .install_prepared_clear_fixture(&clear_id, vec!["job-visible".into()])
        .unwrap();
    crate::jobs::recovery::service::JobRecovery::recover_clear_intents(&jobs).unwrap();
    assert_eq!(
        application.coordinator().prepared_clear_intents().unwrap(),
        vec![(clear_id.clone(), vec!["job-visible".into()])]
    );
    application
        .coordinator()
        .reconcile_prepared_clear(&clear_id, false)
        .unwrap();
    assert!(application
        .coordinator()
        .prepared_clear_intents()
        .unwrap()
        .is_empty());
}

#[test]
fn every_backend_exit_path_transfers_terminalization_to_the_live_retry_owner() {
    let source = include_str!("jobs/recovery/service.rs");
    let reconcile = &source[source.find("async fn reconcile_backend").unwrap()..];
    let supervise = &reconcile[reconcile.find("async fn supervise_cancellation").unwrap()..];
    assert!(
        reconcile[..reconcile.find("async fn supervise_cancellation").unwrap()]
            .contains("retry_terminal_projection(&id, projection).await")
    );
    assert!(supervise[..supervise.find("fn finish_lost").unwrap()]
        .contains("retry_terminal_projection(&id, TerminalProjection::Cancelled)"));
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth: auth.clone(),
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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

    let viewer = auth_store_test_headers(&auth.login("viewer", "password1").unwrap());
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
    let editor = auth_store_test_headers(&auth.login("editor", "password2").unwrap());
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

fn auth_store_test_headers(issued: &crate::auth_store::IssuedSession) -> HeaderMap {
    let credentials = &issued.credentials;
    let pairs = [
        format!("rozt_session={}", credentials.session_token),
        format!("rozt_csrf={}", credentials.csrf_token),
        format!("rozt_view={}", credentials.view_session.as_str()),
    ];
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
        crate::views::auth::CSRF_HEADER_NAME,
        HeaderValue::from_str(csrf).unwrap(),
    );
    headers
}

#[tokio::test]
async fn segment_map_routes_split_redo_detach_and_list_fragments() {
    let dataset = features::segment_map_split_fixture();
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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
    let dataset = features::segment_map_fixture(true);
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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

    let merge =
        |expected: u64| Some(serde_json::json!({"expectedRevision": expected, "a": 20, "b": 30}));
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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
            source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
            blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            #[cfg(feature = "job-sam")]
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
            search_status: crate::search_status::SearchStatusStore::default(),
            fittings: crate::fittings::FittingStore::default(),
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
            source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
            blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
            next_session_id: Arc::new(AtomicU64::new(1)),
            sessions: SessionStore::default(),
            annotations: AnnotationStore::default(),
            features: FeatureStore::default(),
            uploads: test_uploads(),
            jobs,
            auth,
            model_catalog: ModelCatalog::default(),
            #[cfg(feature = "job-sam")]
            sam: None,
            sam_masks: SamMaskStore::default(),
            annotation_snapshots: AnnotationSnapshotStore::default(),
            movies: MovieStore::default(),
            views: ViewStore::default(),
            search_status: crate::search_status::SearchStatusStore::default(),
            fittings: crate::fittings::FittingStore::default(),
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

/// A deformation edit carrying the largest admitted field (8 grids, every control point the
/// protocol allows, incompressible random f64 values) passes the route's body limit; a body past
/// the limit is refused with 413 before it is parsed.
#[tokio::test]
async fn the_largest_admitted_deformation_fits_the_edit_route_limit() {
    let (render_queue, _receiver) = mpsc::channel(1);
    let (jobs, auth) = test_services();
    let state = AppState {
        catalog: test_catalog(HashMap::new(), HashMap::new()),
        catalog_scan: CatalogScanCoordinator::default(),
        registry_config: RegistryConfig::default(),
        render_queue,
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
    };
    let app = app_router(state, Vec::new(), None);
    let grids = newvolim_protocol::BSPLINE_MAX_GRIDS;
    let per_grid = newvolim_protocol::BSPLINE_MAX_TOTAL_CONTROL_POINTS / grids;
    let (nz, ny) = (4usize, 128usize);
    let nx = per_grid / (nz * ny);
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut grid = || {
        let mut ctrl = newvolim_protocol::ControlGrid::zeros(3, [nx, ny, nz]);
        for value in ctrl.values_mut() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *value = ((seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 80.0;
        }
        serde_json::to_value(&ctrl).unwrap()
    };
    let shape = serde_json::json!([nz, ny, nx]);
    let levels: Vec<serde_json::Value> = (1..grids)
        .map(|_| serde_json::json!({"origin_um": [0.0, 0.0, 0.0], "spacing_um": [25.0, 25.0, 50.0], "shape": shape, "ctrl_um": grid()}))
        .collect();
    let field = serde_json::json!({
        "type": "bspline_displacement_v1", "axes": ["x", "y", "z"],
        "origin_um": [0.0, 0.0, 0.0], "spacing_um": [50.0, 50.0, 100.0], "shape": shape,
        "ctrl_um": grid(), "levels": levels, "min_reader_version": 3,
    });
    let parsed: newvolim_protocol::BSplineDisplacementV1 = serde_json::from_value(field.clone()).unwrap();
    parsed.validate().unwrap();
    assert_eq!(parsed.total_control_points(), newvolim_protocol::BSPLINE_MAX_TOTAL_CONTROL_POINTS);
    let body = serde_json::to_vec(&serde_json::json!({"field": field, "reason": "limit test"})).unwrap();
    assert!(body.len() < crate::bootstrap::DEFORMATION_BODY_LIMIT, "{} bytes", body.len());
    let put = |body: Vec<u8>| {
        let app = app.clone();
        async move {
            let request = Request::builder()
                .method("PUT")
                .uri("/v1/datasets/cells3d/layers/1/deformation")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            response.status()
        }
    };
    let status = put(body.clone()).await;
    assert_ne!(status, StatusCode::PAYLOAD_TOO_LARGE, "{} bytes refused", body.len());
    let mut over = body;
    over.resize(crate::bootstrap::DEFORMATION_BODY_LIMIT + 1, b' ');
    assert_eq!(put(over).await, StatusCode::PAYLOAD_TOO_LARGE);
}

/// JSON request bodies may arrive gzip- or zstd-encoded: they are inflated before the handler
/// parses them, the route's body limit counts decompressed bytes (a small compressed body that
/// inflates past it is refused with 413), and unknown encodings are refused with 415.
#[tokio::test]
async fn compressed_json_request_bodies_are_inflated_within_the_route_limit() {
    use std::io::Write as _;
    let (render_queue, _receiver) = mpsc::channel(1);
    let (jobs, auth) = test_services();
    let state = AppState {
        catalog: test_catalog(HashMap::new(), HashMap::new()),
        catalog_scan: CatalogScanCoordinator::default(),
        registry_config: RegistryConfig::default(),
        render_queue,
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
    };
    let app = app_router(state, Vec::new(), None);
    let gzip = |bytes: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    let post = |uri: &'static str, encoding: Option<&'static str>, body: Vec<u8>| {
        let app = app.clone();
        async move {
            let mut request = Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(encoding) = encoding {
                request = request.header(header::CONTENT_ENCODING, encoding);
            }
            let response = app.oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    // A JSON body the restore handler parses but rejects for its content (not a snapshot).
    let restore = "/v1/datasets/cells3d/layers/restore";
    let (plain_status, plain_body) = post(restore, None, b"{}".to_vec()).await;
    assert!(plain_status.is_client_error(), "{plain_status} {plain_body}");
    let (status, body) = post(restore, Some("gzip"), gzip(b"{}")).await;
    assert_eq!((status, &body), (plain_status, &plain_body), "gzip reads like the plain body");
    let (status, body) = post(restore, Some("zstd"), zstd::encode_all(&b"{}"[..], 3).unwrap()).await;
    assert_eq!((status, &body), (plain_status, &plain_body), "zstd reads like the plain body");
    let (status, _) = post(restore, Some("br"), b"{}".to_vec()).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let (status, _) = post(restore, Some("gzip"), b"not gzip".to_vec()).await;
    assert!(status.is_client_error(), "{status}");

    // Restore admits 32 MiB of decompressed JSON: 8 MiB (padding the same document) passes the
    // limit, 40 MiB (a ~40 KB gzip body) does not.
    let padded = |mebibytes: usize| {
        let mut json = vec![b' '; mebibytes << 20];
        json.extend_from_slice(b"{}");
        gzip(&json)
    };
    let (status, body) = post(restore, Some("gzip"), padded(8)).await;
    assert_eq!(status, plain_status, "within the restore limit: {body}");
    assert!(body.contains("schemaVersion"), "the inflated body was parsed: {body}");
    let bomb = padded(40);
    assert!(bomb.len() < 200 << 10, "{}", bomb.len());
    let (status, _) = post(restore, Some("gzip"), bomb).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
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
            HashMap::from([("cells3d".to_owned(), root.clone())]),
            HashMap::new(),
        ),
        catalog_scan: CatalogScanCoordinator::default(),
        registry_config: RegistryConfig::default(),
        render_queue,
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
    };
    let session = state.sessions.session_for("cells3d", &root).unwrap();
    let authorities = session
        .layer_channels()
        .into_iter()
        .filter(|layer| layer.visible)
        .map(|layer| newvolim_protocol::LayerSourceAuthority {
            layer_id: layer.layer_id,
            source: session
                .source_identity(newvolim_scene::LayerId(layer.layer_id), session.timepoint())
                .unwrap(),
        })
        .collect::<Vec<_>>();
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
    let plan_request_body = |orientation: Option<[f32; 4]>, focus_xyz: Option<[f32; 3]>| {
        serde_json::to_string(
            &newvolim_protocol::ScenePlanRequest::new(newvolim_protocol::ScenePlanParameters {
                authorities: authorities.clone(),
                recipe: None,
                width: 32,
                height: 24,
                timepoint: None,
                orbit_x: 0,
                orbit_y: 0,
                zoom: 1.0,
                orientation,
                focus_xyz,
                levels: None,
                excluded_channels: None,
                isosurfaces: None,
            })
            .unwrap(),
        )
        .unwrap()
    };
    let (status, body) = call(app.clone(), "GET", "/v1/datasets/cells3d/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"depthScale": 1.0, "timepoint": 0, "timepointCount": 1})
    );
    let (status, plan_body) = call(
        app.clone(),
        "POST",
        "/v1/datasets/cells3d/portable/plan",
        Some(plan_request_body(None, None)),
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
        app.clone(),
        "POST",
        "/v1/datasets/cells3d/portable/plan",
        Some(plan_request_body(
            Some([0.0, -0.47942555, 0.0, 0.87758255]),
            None,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{oriented_body}");
    let oriented: serde_json::Value = serde_json::from_str(&oriented_body).unwrap();
    assert_ne!(
        oriented["camera"]["originZyx"],
        plan_at_one["camera"]["originZyx"]
    );
    let (status, focused_body) = call(
        app.clone(),
        "POST",
        "/v1/datasets/cells3d/portable/plan",
        Some(plan_request_body(None, Some([0.25, 0.5, 0.75]))),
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
            "POST",
            "/v1/datasets/cells3d/portable/plan",
            Some(plan_request_body(None, None)),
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
            "POST",
            "/v1/datasets/cells3d/portable/plan",
            Some(plan_request_body(None, None)),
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
    };
    let annotation_state = DatasetAnnotationRouteState::from_ref(&state);
    assert_eq!(
        annotation_dataset(&annotation_state, "review").unwrap(),
        overlay
    );
    // No prior image request: the layer must bind the image revision rather than the overlay's metadata.
    let layer = create_annotation_layer(
        State(annotation_state.clone()),
        AxumPath(endpoints::DatasetPath {
            dataset: "review".into(),
        }),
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
        State(annotation_state.clone()),
        AxumPath(endpoints::DatasetLayerPath {
            dataset: "review".into(),
            layer: layer.id,
        }),
        Json(item),
    )
    .await
    .unwrap();
    let saved = save_annotation_layer(
        State(annotation_state),
        AxumPath(endpoints::DatasetLayerPath {
            dataset: "review".into(),
            layer: layer.id,
        }),
    )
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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
    let mut point = QuPathAnnotation::point(8.0, 8.0, newvolim_scene::authoring::Plane::at(1, 0));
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
/// the page never asks, which avoids a second binary attachment per pane-sized frame.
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
    // The shared binary socket packager drops the PFM unless asked. Keep the structural assertion
    // near the wire contract so moving modules cannot silently turn it into a stale text fixture.
    let source = include_str!("render/routes.rs");
    let branch = &source[source.find("if !request.depth {").unwrap()..];
    assert!(branch[..160].contains("rendered.payload.depth = None;"));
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
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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

    let render_state = RenderRouteState::from_ref(&state);
    let default_view = enqueue_render(
        &render_state,
        SessionId::Socket(1),
        FrameRequest {
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            focus_xyz: None,
            dataset: "cells3d".to_owned(),
            render_stream: newvolim_protocol::RenderStreamId::VOLUME,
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
            interactive_quality: 0,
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
    assert!(default_view.payload.color.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(png_dimensions(&default_view.payload.color), [32, 24]);
    assert_ne!(
        default_view.payload.color,
        body.as_ref(),
        "non-default orbit/zoom must alter the rendered Palace frame"
    );

    let orthogonal = enqueue_render(
        &render_state,
        SessionId::Socket(2),
        FrameRequest {
            render_client: newvolim_protocol::RenderClientId::new(std::num::NonZeroU64::MIN),
            focus_xyz: None,
            dataset: "cells3d".to_owned(),
            render_stream: newvolim_protocol::RenderStreamId::VOLUME,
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
            interactive_quality: 0,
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
    let sessions = SessionStore::default().with_physical_state(Some(persistence.path().to_owned()));
    let state = AppState {
        catalog: test_catalog(
            HashMap::from([("surface".into(), root.clone())]),
            HashMap::new(),
        ),
        catalog_scan: CatalogScanCoordinator::default(),
        registry_config: RegistryConfig::default(),
        render_queue,
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: sessions.clone(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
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
    let saved: newvolim_api_contracts::endpoints::PhysicalObjectDocument =
        serde_json::from_slice(&body).unwrap();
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
    let point = QuPathAnnotation::point(1., 1., newvolim_scene::authoring::Plane::at(1, 0));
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
            Some(serde_json::json!({"visible":false,"wireframe":false,"label":"Renamed fit","colorSrgb":[12,34,56],"opacity":0.4,"colorOverrideSrgb":[70,80,90]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let snapshot = sessions.session_for("surface", &root).unwrap();
    let store =
        physical_object_store::PhysicalObjectStore::with_root(Some(persistence.path().to_owned()));
    let reloaded = store.list(&root, &snapshot).unwrap();
    assert!(!reloaded.annotations[0].visible);
    assert_eq!(reloaded.annotations[0].label, "Renamed fit");
    assert_eq!(reloaded.annotations[0].color_srgb, [12, 34, 56]);
    assert_eq!(reloaded.annotations[0].opacity(), 0.4);
    assert_eq!(
        reloaded.annotations[0].color_override_srgb,
        Some([70, 80, 90])
    );
    let (status, body) = call(app.clone(), "DELETE", format!("{prefix}/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let remaining: newvolim_api_contracts::endpoints::PhysicalObjectDocument =
        serde_json::from_slice(&body).unwrap();
    assert!(remaining.annotations.is_empty());
    let mut invalid = document;
    invalid["coordinateUnits"] = serde_json::json!("nanometer");
    let (status, _) = call(app.clone(), "POST", prefix.into(), Some(invalid)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(app.clone(), "DELETE", prefix.into(), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(app, "GET", "/v1/datasets/surface/annotations".into(), None).await;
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

#[test]
fn catalog_listing_reads_the_dataset_versions_file_once() {
    let state_root = tempfile::tempdir().unwrap();
    let image_root = tempfile::tempdir().unwrap();
    let root = image_root.path().to_owned();
    let datasets = (0..1500)
        .map(|index| {
            let path = root.join(format!("d{index:04}.zarr"));
            std::fs::create_dir_all(&path).unwrap();
            (format!("dataset-{index:04}"), path)
        })
        .collect::<HashMap<_, _>>();
    let sources = vec![CatalogSourceConfig {
        id: "data".into(),
        display_name: "Data".into(),
        root: Some(root),
        writable: false,
    }];
    let entries = dataset_list_entries(&datasets, &sources);
    let identity = CatalogIdentityIndex::build(&datasets, &HashMap::new()).unwrap();
    let catalog = Arc::new(RwLock::new(Arc::new(LiveCatalogSnapshot {
        identity,
        datasets,
        entries,
        ..Default::default()
    })));
    let mut sessions = SessionStore::default();
    sessions.dataset_versions =
        crate::dataset_version_store::DatasetVersionStore::open(Some(state_root.path())).unwrap();
    let query = crate::catalog::service::CatalogQuery::new(
        catalog,
        CatalogScanCoordinator::default(),
        RegistryConfig::default(),
        sessions.clone(),
    );
    // The first listing allocates and persists every version.
    assert_eq!(query.dataset_list().unwrap().records.len(), 1500);
    let before = sessions.dataset_versions.disk_reads();
    let list = query.dataset_list().unwrap();
    assert_eq!(list.records.len(), 1500);
    assert_eq!(sessions.dataset_versions.disk_reads() - before, 1);
}

/// Two channels of 8x8x4 u16 voxels in 4x4x2 chunks (a 2x2x2 chunk grid per channel). Every
/// voxel is unique: `1000 c + 100 z + 10 y + x`.
fn write_content_chunk_test_store(root: &std::path::Path) {
    use serde_json::json;
    use std::fs;
    fs::create_dir_all(root).unwrap();
    let metadata = json!({"zarr_format":3,"node_type":"group","attributes":{
        "multiscales":[{"version":"0.4","axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.,1.,1.,1.]}]}]}],
        "omero":{"channels":[{"active":true,"window":{"start":0,"end":4000,"min":0,"max":65535}},{"active":true,"window":{"start":0,"end":4000,"min":0,"max":65535}}]}
    }});
    fs::write(
        root.join("zarr.json"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    let array = root.join("0");
    fs::create_dir_all(&array).unwrap();
    let md = json!({"zarr_format":3,"node_type":"array","shape":[2,4,8,8],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,2,4,4]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}});
    fs::write(array.join("zarr.json"), serde_json::to_vec(&md).unwrap()).unwrap();
    for c in 0..2_u16 {
        for cz in 0..2_u16 {
            for cy in 0..2_u16 {
                for cx in 0..2_u16 {
                    let directory = array.join(format!("c/{c}/{cz}/{cy}"));
                    fs::create_dir_all(&directory).unwrap();
                    let mut values = Vec::new();
                    for z in 0..2 {
                        for y in 0..4 {
                            for x in 0..4 {
                                let v = 1000 * c
                                    + 100 * (cz * 2 + z)
                                    + 10 * (cy * 4 + y)
                                    + (cx * 4 + x);
                                values.extend_from_slice(&v.to_le_bytes());
                            }
                        }
                    }
                    fs::write(directory.join(cx.to_string()), values).unwrap();
                }
            }
        }
    }
}

fn content_chunk_test_state(root: &std::path::Path) -> AppState {
    let (render_queue, _receiver) = mpsc::channel(1);
    let (jobs, auth) = test_services();
    AppState {
        catalog: test_catalog(
            HashMap::from([("A".to_owned(), root.to_path_buf())]),
            HashMap::new(),
        ),
        catalog_scan: CatalogScanCoordinator::default(),
        registry_config: RegistryConfig::default(),
        render_queue,
        source_chunks: crate::render::source_chunks::SourceChunkService::for_tests(),
        blocking_work: crate::server_services::BlockingWorkLimiter::new(8).unwrap(),
        next_session_id: Arc::new(AtomicU64::new(1)),
        sessions: SessionStore::default(),
        annotations: AnnotationStore::default(),
        features: FeatureStore::default(),
        uploads: test_uploads(),
        jobs,
        auth,
        model_catalog: ModelCatalog::default(),
        #[cfg(feature = "job-sam")]
        sam: None,
        sam_masks: SamMaskStore::default(),
        annotation_snapshots: AnnotationSnapshotStore::default(),
        movies: MovieStore::default(),
        views: ViewStore::default(),
        search_status: crate::search_status::SearchStatusStore::default(),
        fittings: crate::fittings::FittingStore::default(),
    }
}

fn content_chunk_url(
    path: &endpoints::DatasetSourceContentChunksPath,
    list: &newvolim_protocol::SourceContentChunkList,
) -> String {
    format!(
        "{}?{}",
        newvolim_api_contracts::render_path::<endpoints::PortableSourceContentChunks>(path)
            .unwrap(),
        serde_urlencoded::to_string(list.to_query()).unwrap()
    )
}

async fn session_route_plane_bytes(
    state: &AppState,
    root: &std::path::Path,
    plane: newvolim_protocol::OrthogonalPlane,
    cut: u32,
    source_index: u32,
    list: &newvolim_protocol::SourceContentChunkList,
) -> Vec<u8> {
    use crate::dataset::scene::routes::browser_source_chunks;
    use axum::response::IntoResponse;
    let scope = test_view_session(41);
    let session = REQUEST_VIEW_SCOPE.sync_scope(Some(scope.clone()), || {
        state.sessions.session_for("A", root).unwrap()
    });
    let source = session
        .source_identity(newvolim_scene::LayerId(0), 0)
        .unwrap();
    let (chunks, regions) = match list {
        newvolim_protocol::SourceContentChunkList::Chunks(chunks) => (chunks.clone(), Vec::new()),
        newvolim_protocol::SourceContentChunkList::Regions(regions) => {
            (Vec::new(), regions.clone())
        }
    };
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    let request = newvolim_protocol::SourcePlaneChunksRequest {
        batch_generation: GENERATION.fetch_add(1, Ordering::Relaxed),
        render_client: newvolim_protocol::RenderClientId::new(
            std::num::NonZeroU64::new(7).unwrap(),
        ),
        render_stream: newvolim_protocol::RenderStreamId::pane(0),
        layer_id: 0,
        source,
        level: 0,
        source_index,
        plane,
        cut,
        chunks,
        regions,
    };
    let response = REQUEST_VIEW_SCOPE
        .scope(
            Some(scope),
            browser_source_chunks(
                State(crate::dataset::DatasetSessionRouteState::from_ref(state)),
                AxumPath(endpoints::DatasetPath {
                    dataset: "A".into(),
                }),
                Json(request),
            ),
        )
        .await
        .map_err(|error| error.into_response().status())
        .unwrap()
        .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

#[tokio::test]
async fn content_chunk_route_serves_session_route_bytes_with_immutable_caching() {
    use newvolim_protocol::{
        decode_source_chunks_binary, source_content_revision, OrthogonalPlane, SourceChunkValues,
        SourceContentChunkList, SourcePlaneChunkRegion, Xyz,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("image.zarr");
    write_content_chunk_test_store(&root);
    let state = content_chunk_test_state(&root);
    let dataset = dataset_identity::stable_dataset_id(&root).unwrap();
    let source_revision = state.sessions.revision_for("A", &root).unwrap();
    let revision = source_content_revision(&source_revision);
    assert!(source_revision.starts_with("dataset-v"));
    assert!(revision.starts_with("dataset-v") && revision.contains(".zarr-metadata-sha256:"));
    // The router with a page directory, so the server-wide API cache policy is in force.
    let pages = tempfile::tempdir().unwrap();
    let app = app_router(state.clone(), Vec::new(), Some(pages.path().to_path_buf()));

    let path = |plane: OrthogonalPlane, cut: u32, channel: u32| {
        endpoints::DatasetSourceContentChunksPath {
            dataset: dataset.as_str().to_owned(),
            revision: revision.clone(),
            level: 0,
            channel,
            timepoint: 0,
            plane: plane.route_token().to_owned(),
            cut,
        }
    };
    let cases = [
        // Full chunk planes: XY at z=3 (second Z chunk), all four chunks of channel 1.
        (
            OrthogonalPlane::Xy,
            3,
            1,
            SourceContentChunkList::Chunks(vec![
                Xyz([0, 0, 1]),
                Xyz([0, 1, 1]),
                Xyz([1, 0, 1]),
                Xyz([1, 1, 1]),
            ]),
        ),
        // XZ at y=6 through two chunks of channel 0.
        (
            OrthogonalPlane::Xz,
            6,
            0,
            SourceContentChunkList::Chunks(vec![Xyz([0, 1, 0]), Xyz([1, 1, 1])]),
        ),
        // Cropped transport regions.
        (
            OrthogonalPlane::Yz,
            5,
            0,
            SourceContentChunkList::Regions(vec![
                SourcePlaneChunkRegion {
                    chunk: Xyz([1, 0, 0]),
                    offset_uv: [1, 0],
                    extent_uv: [2, 2],
                },
                SourcePlaneChunkRegion {
                    chunk: Xyz([1, 1, 1]),
                    offset_uv: [0, 1],
                    extent_uv: [4, 1],
                },
            ]),
        ),
    ];
    for (plane, cut, channel, list) in cases {
        let url = content_chunk_url(&path(plane, cut, channel), &list);
        let response = app
            .clone()
            .oneshot(Request::builder().uri(&url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{url}");
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, max-age=31536000, immutable"
        );
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        let etag = response
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert!(etag.starts_with("\"sc1-") && etag.ends_with('"'), "{etag}");
        let get = to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        let post = session_route_plane_bytes(&state, &root, plane, cut, channel, &list).await;
        assert_eq!(get, post, "GET and POST bytes differ for {url}");
        // The values are the scientific voxels, not merely equal garbage.
        let decoded = decode_source_chunks_binary(&get, list.len()).unwrap();
        let frame = plane.frame();
        for (index, values) in decoded.iter().enumerate() {
            let SourceChunkValues::U16(values) = values else {
                panic!("u16 source decoded as {values:?}");
            };
            let (chunk, offset, extent) = match &list {
                SourceContentChunkList::Chunks(chunks) => (chunks[index], [0, 0], [4, 4]),
                SourceContentChunkList::Regions(regions) => (
                    regions[index].chunk,
                    regions[index].offset_uv,
                    regions[index].extent_uv,
                ),
            };
            let shape = [4_u32, 4, 2];
            let extent = [
                extent[0].min(shape[frame.horizontal.index()]),
                extent[1].min(shape[frame.vertical.index()]),
            ];
            assert_eq!(values.len(), (extent[0] * extent[1]) as usize);
            for v in 0..extent[1] {
                for h in 0..extent[0] {
                    let mut voxel = [0_u32; 3];
                    voxel[frame.horizontal.index()] = chunk.0[frame.horizontal.index()]
                        * shape[frame.horizontal.index()]
                        + offset[0]
                        + h;
                    voxel[frame.vertical.index()] = chunk.0[frame.vertical.index()]
                        * shape[frame.vertical.index()]
                        + offset[1]
                        + v;
                    voxel[frame.cut.index()] = cut;
                    let expected = 1000 * channel + 100 * voxel[2] + 10 * voxel[1] + voxel[0];
                    assert_eq!(
                        u32::from(values[(v * extent[0] + h) as usize]),
                        expected,
                        "{url} chunk {index} at h={h} v={v}"
                    );
                }
            }
        }

        // A conditional request for the same URL is answered without a body.
        let revalidated = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&url)
                    .header(header::IF_NONE_MATCH, &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            revalidated.headers().get(header::ETAG).unwrap(),
            etag.as_str()
        );
        assert_eq!(
            revalidated.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, max-age=31536000, immutable"
        );
        assert!(to_bytes(revalidated.into_body(), usize::MAX)
            .await
            .unwrap()
            .is_empty());
    }

    // A view session header does not change the content route's reply.
    let list = SourceContentChunkList::Chunks(vec![Xyz([0, 0, 0])]);
    let url = content_chunk_url(&path(OrthogonalPlane::Xy, 0, 0), &list);
    let plain = app
        .clone()
        .oneshot(Request::builder().uri(&url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let plain_etag = plain.headers().get(header::ETAG).cloned().unwrap();
    let plain = to_bytes(plain.into_body(), usize::MAX).await.unwrap();
    let other_url = content_chunk_url(&path(OrthogonalPlane::Xy, 1, 0), &list);
    let other = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&other_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(other.headers().get(header::ETAG).unwrap(), &plain_etag);
    assert_ne!(
        to_bytes(other.into_body(), usize::MAX).await.unwrap(),
        plain
    );
}

#[tokio::test]
async fn content_chunk_route_rejects_stale_revisions_aliases_and_bad_keys() {
    use newvolim_protocol::{source_content_revision, SourceContentChunkList, Xyz};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("image.zarr");
    write_content_chunk_test_store(&root);
    let state = content_chunk_test_state(&root);
    let dataset = dataset_identity::stable_dataset_id(&root).unwrap();
    let source_revision = state.sessions.revision_for("A", &root).unwrap();
    let revision = source_content_revision(&source_revision);
    let app = app_router(state.clone(), Vec::new(), None);
    let get = |uri: String| {
        let app = app.clone();
        async move {
            app.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap()
        }
    };
    let list = SourceContentChunkList::Chunks(vec![Xyz([0, 0, 0])]);
    let base = endpoints::DatasetSourceContentChunksPath {
        dataset: dataset.as_str().to_owned(),
        revision: revision.clone(),
        level: 0,
        channel: 0,
        timepoint: 0,
        plane: "xy".into(),
        cut: 0,
    };
    assert_eq!(
        get(content_chunk_url(&base, &list)).await.status(),
        StatusCode::OK
    );

    // Revision mismatch: a digest that is not the dataset's current content.
    let stale = endpoints::DatasetSourceContentChunksPath {
        revision: "zarr-metadata-sha256:00".into(),
        ..base.clone()
    };
    let response = get(content_chunk_url(&stale, &list)).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_ne!(
        response.headers().get(header::CACHE_CONTROL),
        Some(&HeaderValue::from_static(
            "private, max-age=31536000, immutable"
        ))
    );
    // The full source revision (with its publication counter) is not a content revision.
    let with_publication = endpoints::DatasetSourceContentChunksPath {
        revision: source_revision.replace(';', "_"),
        ..base.clone()
    };
    assert_eq!(
        get(content_chunk_url(&with_publication, &list))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    // After a publication the old revision stays valid only if the content is unchanged; a
    // republished dataset with changed metadata answers 409.
    std::fs::write(
        root.join("0/zarr.json"),
        std::fs::read_to_string(root.join("0/zarr.json"))
            .unwrap()
            .replace("\"attributes\":{}", "\"attributes\":{\"edited\":true}"),
    )
    .unwrap();
    state
        .sessions
        .evict_dataset(dataset.as_str(), &root)
        .unwrap();
    assert_eq!(
        get(content_chunk_url(&base, &list)).await.status(),
        StatusCode::CONFLICT
    );
    let republished = state.sessions.revision_for("A", &root).unwrap();
    let current = endpoints::DatasetSourceContentChunksPath {
        revision: source_content_revision(&republished),
        ..base.clone()
    };
    assert_eq!(
        get(content_chunk_url(&current, &list)).await.status(),
        StatusCode::OK
    );

    // Unknown dataset and catalog aliases are not content addresses.
    let unknown = endpoints::DatasetSourceContentChunksPath {
        dataset: "ds_unknown".into(),
        ..current.clone()
    };
    assert_eq!(
        get(content_chunk_url(&unknown, &list)).await.status(),
        StatusCode::NOT_FOUND
    );
    let alias = endpoints::DatasetSourceContentChunksPath {
        dataset: "A".into(),
        ..current.clone()
    };
    assert_eq!(
        get(content_chunk_url(&alias, &list)).await.status(),
        StatusCode::NOT_FOUND
    );

    // Malformed keys are client errors.
    let route =
        newvolim_api_contracts::render_path::<endpoints::PortableSourceContentChunks>(&current)
            .unwrap();
    for query in [
        "",
        "chunks=",
        "chunks=0.0",
        "chunks=00.0.0",
        "chunks=1.0.0_0.0.0",
        "chunks=0.0.0&regions=0.0.0.0.0.1.1",
        "chunks=0.0.0&viewScope=x",
        "regions=0.0.0.0.0.0.1",
    ] {
        assert_eq!(
            get(format!("{route}?{query}")).await.status(),
            StatusCode::BAD_REQUEST,
            "{query}"
        );
    }
    for bad in [
        // Plane token, cut outside the source, chunk outside the grid, chunk off the cut,
        // channel outside the source, crop outside its chunk, missing level, timepoint without T.
        endpoints::DatasetSourceContentChunksPath {
            plane: "xw".into(),
            ..current.clone()
        },
        endpoints::DatasetSourceContentChunksPath {
            cut: 4,
            ..current.clone()
        },
        endpoints::DatasetSourceContentChunksPath {
            channel: 2,
            ..current.clone()
        },
        endpoints::DatasetSourceContentChunksPath {
            level: 1,
            ..current.clone()
        },
        endpoints::DatasetSourceContentChunksPath {
            timepoint: 1,
            ..current.clone()
        },
    ] {
        assert_eq!(
            get(content_chunk_url(&bad, &list)).await.status(),
            StatusCode::BAD_REQUEST,
            "{bad:?}"
        );
    }
    for list in [
        SourceContentChunkList::Chunks(vec![Xyz([2, 0, 0])]),
        SourceContentChunkList::Chunks(vec![Xyz([0, 0, 1])]),
        SourceContentChunkList::Regions(vec![newvolim_protocol::SourcePlaneChunkRegion {
            chunk: Xyz([0, 0, 0]),
            offset_uv: [3, 0],
            extent_uv: [2, 1],
        }]),
    ] {
        assert_eq!(
            get(content_chunk_url(&current, &list)).await.status(),
            StatusCode::BAD_REQUEST,
            "{list:?}"
        );
    }
}

#[test]
fn content_chunk_paths_render_and_etags_follow_the_key() {
    use crate::dataset::scene::routes::{content_chunks_etag, if_none_match_hits};
    use newvolim_protocol::{SourceContentChunkList, Xyz};
    let path = endpoints::DatasetSourceContentChunksPath {
        dataset: "ds_abc".into(),
        revision: "zarr-metadata-sha256:0f".into(),
        level: 2,
        channel: 1,
        timepoint: 0,
        plane: "xz".into(),
        cut: 17,
    };
    let list = SourceContentChunkList::Chunks(vec![Xyz([0, 1, 2]), Xyz([3, 1, 2])]);
    assert_eq!(
        content_chunk_url(&path, &list),
        "/v1/datasets/ds_abc/content/zarr-metadata-sha256%3A0f/source-chunks/2/1/0/xz/17?chunks=0.1.2_3.1.2"
    );
    let etag = content_chunks_etag(&path, &list, None);
    assert_eq!(etag, content_chunks_etag(&path.clone(), &list.clone(), None));
    for changed in [
        endpoints::DatasetSourceContentChunksPath {
            revision: "zarr-metadata-sha256:10".into(),
            ..path.clone()
        },
        endpoints::DatasetSourceContentChunksPath {
            cut: 18,
            ..path.clone()
        },
        endpoints::DatasetSourceContentChunksPath {
            channel: 0,
            ..path.clone()
        },
    ] {
        assert_ne!(content_chunks_etag(&changed, &list, None), etag);
    }
    assert_ne!(
        content_chunks_etag(&path, &SourceContentChunkList::Chunks(vec![Xyz([0, 1, 2])]), None),
        etag
    );
    let slab = newvolim_protocol::SourceSlabRange::parse("max.2.3").unwrap();
    assert_ne!(content_chunks_etag(&path, &list, Some(slab)), etag);
    let mut headers = HeaderMap::new();
    assert!(!if_none_match_hits(&headers, &etag));
    headers.insert(
        header::IF_NONE_MATCH,
        HeaderValue::from_str(&format!("\"other\", W/{etag}")).unwrap(),
    );
    assert!(if_none_match_hits(&headers, &etag));
    headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
    assert!(if_none_match_hits(&headers, &etag));
}

#[path = "search_status/tests/routes.rs"]
mod search_status_route_tests;

#[path = "fittings/tests/routes.rs"]
mod fitting_route_tests;

/// Read-only accounts can follow a search but not answer (AuthStore is built only here, in tests.rs).
#[tokio::test]
async fn search_status_answers_respect_access_classes() {
    let base = tempfile::tempdir().unwrap();
    let auth = AuthStore::open(&base.path().join("auth.sqlite3"), true, false, 1).unwrap();
    auth.add_user("viewer", "password1", true).unwrap();
    auth.add_user("editor", "password2", false).unwrap();
    let viewer = auth_store_test_headers(&auth.login("viewer", "password1").unwrap());
    let editor = auth_store_test_headers(&auth.login("editor", "password2").unwrap());
    let (state, catalog) = search_status_route_tests::search_state(base.path());
    let mut state = state;
    state.auth = auth;
    let app = app_router(state, Vec::new(), None);
    let answer = serde_json::json!({"question_id": "Q2", "action": {"type": "accept"}});

    assert_eq!(search_status_route_tests::send(&app, "GET", "/v1/search-status/demo/questions", None, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(search_status_route_tests::send(&app, "GET", "/v1/search-status/demo/questions", Some(&viewer), None).await.0, StatusCode::OK);
    assert_eq!(search_status_route_tests::send(&app, "POST", "/v1/search-status/demo/answers", Some(&viewer), Some(answer.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        search_status_route_tests::send(&app, "POST", "/v1/search-status", Some(&viewer), Some(serde_json::json!({"id": "x", "path": catalog.display().to_string()}))).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(std::fs::read_dir(catalog.join("decisions/inbox")).unwrap().count(), 0);

    let (status, body) = search_status_route_tests::send(&app, "POST", "/v1/search-status/demo/answers", Some(&editor), Some(answer)).await;
    assert_eq!(status, StatusCode::CREATED);
    let receipt: newvolim_search_status::api::DecisionReceipt = serde_json::from_slice(&body).unwrap();
    assert_eq!(receipt.decision.author, "editor");
    assert_eq!(receipt.decision.kind, "accept");
    assert!(catalog.join("decisions/inbox").join(&receipt.inbox_file).is_file());
}
