//! The access policy: the whitelist of every operation the server performs for a client.
//!
//! Each API route and method is one named [`Operation`] with an [`AccessClass`] and an audit
//! flag. The access gate looks the request's matched route up here before anything else runs:
//!
//! - a route that is not listed is refused, so a new route stays unusable until it is reviewed
//!   and classified here;
//! - read-only accounts get `Public`, `Read` and `View` operations only, so they can never
//!   change data or run jobs;
//! - every permitted call of an audited operation is written to the audit log, with its actor,
//!   before it runs.
//!
//! This table is the one place to review what users are trusted to do. A test checks that it
//! and the router name exactly the same routes.

use newvolim_protocol::{
    endpoints,
    AccessClass::{self, Jobs, Write},
    RouteContract,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Operation {
    pub method: &'static str,
    /// The route pattern exactly as the router registers it.
    pub path: &'static str,
    /// Stable name, as written to the audit log (`op:<name>`).
    pub name: &'static str,
    pub access: AccessClass,
    pub audited: bool,
}

const fn op(
    method: &'static str,
    path: &'static str,
    name: &'static str,
    access: AccessClass,
) -> Operation {
    // Every operation that changes data or controls jobs is audited by default.
    let audited = matches!(access, Write | Jobs);
    Operation {
        method,
        path,
        name,
        access,
        audited,
    }
}

const fn contract<R: RouteContract>(name: &'static str) -> Operation {
    op(R::METHOD.as_str(), R::PATH, name, R::ACCESS)
}

/// A `Write` operation too frequent to audit call by call (brush strokes, previews). It is
/// still refused to read-only accounts; what it leads to is audited when it is accepted.
const fn unaudited(operation: Operation) -> Operation {
    Operation {
        audited: false,
        ..operation
    }
}

pub const OPERATIONS: &[Operation] = &[
    // Pure bounded image computation; preview performs no annotation mutation.
    contract::<endpoints::LegacyVesselTracingPreview>("vessel_tracing.preview"),
    contract::<endpoints::LegacyDisplayLayerPlacement>("display.layer_placement"),
    contract::<endpoints::LegacyDisplayComparisonRestore>("display.comparison_restore"),
    contract::<endpoints::LegacyDisplayInstanceOverlays>("display.instance_overlays"),
    contract::<endpoints::LegacyAnnotationsInstanceSources>("annotations.instance_sources"),
    contract::<endpoints::LegacyAnnotationsInstanceOwners>("annotations.instance_owners"),
    // Service and sign-in.
    contract::<endpoints::Health>("health"),
    contract::<endpoints::AuthSessionRoute>("auth.session"),
    contract::<endpoints::AuthLogin>("auth.login"),
    contract::<endpoints::AuthGuest>("auth.guest"),
    contract::<endpoints::AuthLogout>("auth.logout"),
    contract::<endpoints::AuthPolicy>("auth.policy"),
    // Installed model metadata contains no server paths or executable arguments.
    contract::<endpoints::LegacyModelsList>("models.list"),
    contract::<endpoints::LegacyModelsAliasSet>("models.alias.set"),
    contract::<endpoints::LegacyModelsArchiveSet>("models.archive.set"),
    contract::<endpoints::LegacyModelsPreviewArtifact>("models.preview_artifact"),
    contract::<endpoints::LegacyAnnotationSnapshotsGet>("annotation_snapshots.get"),
    // Rendering.
    contract::<endpoints::RenderFrame>("frame.render"),
    contract::<endpoints::FrameSocket>("frame.socket"),
    // Dataset discovery.
    contract::<endpoints::ListDatasets>("datasets.list"),
    contract::<endpoints::InvalidateDataset>("datasets.invalidate"),
    contract::<endpoints::LegacyDatasetsScanStatus>("datasets.scan_status"),
    contract::<endpoints::LegacyDatasetsRescan>("datasets.rescan"),
    contract::<endpoints::CatalogDirectories>("catalog.directories.list"),
    contract::<endpoints::CatalogCreateDirectory>("catalog.directories.create"),
    contract::<endpoints::CatalogMove>("catalog.datasets.move"),
    contract::<endpoints::LegacyDatasetsMetadataRefresh>("datasets.metadata.refresh"),
    contract::<endpoints::LegacyDatasetsMetadataPatch>("datasets.metadata.patch"),
    contract::<endpoints::LegacyCollectionsList>("collections.list"),
    contract::<endpoints::LegacyCollectionsRescan>("collections.rescan"),
    contract::<endpoints::LegacyCollectionsGet>("collections.get"),
    contract::<endpoints::LegacyCollectionsRefreshMetadata>("collections.refresh_metadata"),
    contract::<endpoints::LegacyCollectionsEmbedding>("collections.embedding"),
    contract::<endpoints::LegacyCollectionsQueryEmbedding>("collections.query_embedding"),
    contract::<endpoints::LegacyCollectionsQueryHistogram>("collections.query_histogram"),
    contract::<endpoints::LegacyCollectionsLookupObjects>("collections.lookup_objects"),
    contract::<endpoints::LegacyCollectionsObjectCrop>("collections.object_crop"),
    contract::<endpoints::ListPlates>("plates.list"),
    contract::<endpoints::GetPlate>("plates.detail"),
    contract::<endpoints::LegacyDatasetsThumbnail>("datasets.thumbnail"),
    contract::<endpoints::LegacyDatasetImageDescriptor>("dataset.image_descriptor"),
    contract::<endpoints::LegacyDatasetImageGroup>("dataset.image_group"),
    contract::<endpoints::LegacyDatasetMetadataGet>("dataset.metadata.get"),
    contract::<endpoints::LegacyDatasetMetadataReplace>("dataset.metadata.replace"),
    // Jobs.
    contract::<endpoints::JobDefinitions>("jobs.definitions"),
    contract::<endpoints::LegacyJobsDefinitionsV2>("jobs.definitions_v2"),
    contract::<endpoints::LegacyJobsCompatibility>("jobs.compatibility"),
    contract::<endpoints::CompatibleJobDefinitionsRoute>("jobs.compatible_definitions"),
    contract::<endpoints::CreateJobLaunchDraft>("jobs.drafts.create"),
    contract::<endpoints::LegacyJobsDraftsGet>("jobs.drafts.get"),
    contract::<endpoints::LegacyJobsDraftsPatch>("jobs.drafts.patch"),
    contract::<endpoints::LegacyJobsDraftsDelete>("jobs.drafts.delete"),
    contract::<endpoints::SubmitJobBatch>("jobs.batch.submit"),
    contract::<endpoints::LegacyJobsBatchGet>("jobs.batch.get"),
    contract::<endpoints::LegacyJobsBatchCancel>("jobs.batch.cancel"),
    contract::<endpoints::LegacyJobsOutputRoots>("jobs.output_roots"),
    contract::<endpoints::LegacyUploadsCreate>("uploads.create"),
    contract::<endpoints::LegacyUploadsStatus>("uploads.status"),
    contract::<endpoints::LegacyUploadsDelete>("uploads.delete"),
    contract::<endpoints::LegacyUploadsComplete>("uploads.complete"),
    contract::<endpoints::LegacyUploadsAppend>("uploads.append"),
    contract::<endpoints::ListJobs>("jobs.list"),
    contract::<endpoints::SubmitJob>("jobs.submit"),
    contract::<endpoints::JobProjection>("jobs.projection"),
    contract::<endpoints::LegacyJobsProjections>("jobs.projections"),
    contract::<endpoints::LegacyJobsNotifications>("jobs.notifications"),
    contract::<endpoints::LegacyJobsClearCompleted>("jobs.clear_completed"),
    contract::<endpoints::JobDetailRoute>("jobs.detail"),
    contract::<endpoints::LegacyJobsClear>("jobs.clear"),
    contract::<endpoints::LegacyJobsProgress>("jobs.progress"),
    contract::<endpoints::LegacyJobsEvents>("jobs.events"),
    contract::<endpoints::LegacyJobsStdout>("jobs.stdout"),
    contract::<endpoints::LegacyJobsStderr>("jobs.stderr"),
    contract::<endpoints::LegacyJobsArtifact>("jobs.artifact"),
    contract::<endpoints::LegacyJobsCancel>("jobs.cancel"),
    contract::<endpoints::LegacyJobsPause>("jobs.pause"),
    contract::<endpoints::LegacyJobsResume>("jobs.resume"),
    contract::<endpoints::LegacyJobsApprove>("jobs.approve"),
    contract::<endpoints::LegacyJobsReject>("jobs.reject"),
    contract::<endpoints::LegacyJobsPreview>("jobs.preview"),
    contract::<endpoints::LegacyJobsPreviewTile>("jobs.preview_tile"),
    contract::<endpoints::LegacyJobsPreviewPlaneTile>("jobs.preview_plane_tile"),
    contract::<endpoints::LegacyAnnotationSnapshotsList>("annotation_snapshots.list"),
    contract::<endpoints::LegacyJobsRetryCleanup>("jobs.retry_cleanup"),
    contract::<endpoints::LegacyJobsRetry>("jobs.retry"),
    // Image data.
    contract::<endpoints::LegacyDatasetZarr>("dataset.zarr"),
    contract::<endpoints::LegacyDatasetTile>("dataset.tile"),
    contract::<endpoints::LegacyDatasetPlaneTile>("dataset.plane_tile"),
    contract::<endpoints::LegacyDatasetFeatures>("dataset.features"),
    contract::<endpoints::LegacyAnnotationSnapshotsCreate>("annotation_snapshots.create"),
    contract::<endpoints::LegacyMoviesList>("movies.list"),
    contract::<endpoints::LegacyMoviesCreate>("movies.create"),
    contract::<endpoints::LegacyMoviesGet>("movies.get"),
    contract::<endpoints::LegacyMoviesThumbnail>("movies.thumbnail"),
    contract::<endpoints::LegacyMoviesUpdate>("movies.update"),
    contract::<endpoints::LegacyMoviesDelete>("movies.delete"),
    contract::<endpoints::LegacyBookmarksList>("bookmarks.list"),
    contract::<endpoints::LegacyBookmarksCreate>("bookmarks.create"),
    contract::<endpoints::LegacyBookmarksGet>("bookmarks.get"),
    contract::<endpoints::LegacyBookmarksUpdate>("bookmarks.update"),
    contract::<endpoints::LegacyBookmarksDelete>("bookmarks.delete"),
    contract::<endpoints::LegacyBookmarksShare>("bookmarks.share"),
    contract::<endpoints::LegacySharedViewsCreate>("shared_views.create"),
    contract::<endpoints::LegacySharedViewsList>("shared_views.list"),
    contract::<endpoints::LegacySharedViewsGet>("shared_views.get"),
    contract::<endpoints::LegacySharedViewsRevoke>("shared_views.revoke"),
    contract::<endpoints::TrackingEdits>("tracking.edit"),
    unaudited(contract::<endpoints::LegacyLabelsPaint>("labels.paint")),
    contract::<endpoints::LegacyDatasetRegions>("dataset.regions"),
    contract::<endpoints::LegacyDatasetPlaneProfile>("dataset.plane_profile"),
    // Interactive SAM segmentation: changes label data, so never read-only.
    unaudited(contract::<endpoints::LegacySamPreview>("sam.preview")),
    unaudited(contract::<endpoints::LegacySamWorkAreaList>(
        "sam.work_area_list",
    )),
    unaudited(contract::<endpoints::LegacySamWorkAreaCreate>(
        "sam.work_area_create",
    )),
    unaudited(contract::<endpoints::LegacySamWorkAreaRead>(
        "sam.work_area_read",
    )),
    unaudited(contract::<endpoints::LegacySamWorkAreaEdit>(
        "sam.work_area_edit",
    )),
    contract::<endpoints::LegacySamWorkAreaDelete>("sam.work_area_delete"),
    unaudited(contract::<endpoints::LegacySamWorkAreaPreview>(
        "sam.work_area_preview",
    )),
    unaudited(contract::<endpoints::LegacySamWorkAreaClear>(
        "sam.work_area_clear",
    )),
    unaudited(contract::<endpoints::LegacySamMaskSessionCreate>(
        "sam.mask_session_create",
    )),
    unaudited(contract::<endpoints::LegacySamMaskSessionEdit>(
        "sam.mask_session_edit",
    )),
    unaudited(contract::<endpoints::LegacySamMaskSessionDelete>(
        "sam.mask_session_delete",
    )),
    contract::<endpoints::LegacySamAccept>("sam.accept"),
    contract::<endpoints::LegacySamPropagationStart>("sam.propagation_start"),
    contract::<endpoints::LegacySamPropagationStatus>("sam.propagation_status"),
    contract::<endpoints::LegacySamPropagationCancel>("sam.propagation_cancel"),
    contract::<endpoints::LegacySamPropagationSlice>("sam.propagation_slice"),
    contract::<endpoints::LegacySamPropagationCorrect>("sam.propagation_correct"),
    contract::<endpoints::LegacySamPropagationCommit>("sam.propagation_commit"),
    // Labels and objects.
    contract::<endpoints::LegacyLabelsTile>("labels.tile"),
    contract::<endpoints::LegacyLabelsPlaneTile>("labels.plane_tile"),
    contract::<endpoints::LegacyLabelsRawPlaneTile>("labels.raw_plane_tile"),
    contract::<endpoints::LegacyLabelsValue>("labels.value"),
    contract::<endpoints::LegacyLabelsReview>("labels.review"),
    contract::<endpoints::LegacyLabelsReviewEdit>("labels.review_edit"),
    contract::<endpoints::LegacyLabelsReviewItem>("labels.review_item"),
    contract::<endpoints::SegmentMapStatusRoute>("labels.segment_map"),
    contract::<endpoints::SegmentMapMerge>("labels.segment_map_merge"),
    contract::<endpoints::SegmentMapUndo>("labels.segment_map_undo"),
    contract::<endpoints::SegmentMapRedo>("labels.segment_map_redo"),
    contract::<endpoints::SegmentMapSplit>("labels.segment_map_split"),
    contract::<endpoints::SegmentMapDetach>("labels.segment_map_detach"),
    contract::<endpoints::SegmentInfoRoute>("labels.segment_info"),
    contract::<endpoints::LegacyObjectsQuery>("objects.query"),
    contract::<endpoints::LegacyObjectsRow>("objects.row"),
    contract::<endpoints::LegacyObjectsItem>("objects.item"),
    contract::<endpoints::LegacyObjectsReview>("objects.review"),
    contract::<endpoints::LegacyObjectsReviewEdit>("objects.review_edit"),
    contract::<endpoints::ObjectReviewFromGate>("objects.review_from_gate"),
    contract::<endpoints::ObjectGatePlot>("objects.gate_plot"),
    contract::<endpoints::ObjectGateEvaluate>("objects.gate_evaluate"),
    contract::<endpoints::ObjectExport>("objects.export"),
    contract::<endpoints::LegacyObjectsMarkers3d>("objects.markers_3d"),
    contract::<endpoints::LegacySegmentationsTrash>("segmentations.trash"),
    contract::<endpoints::LegacySegmentationsTrashList>("segmentations.trash_list"),
    contract::<endpoints::LegacySegmentationsRestore>("segmentations.restore"),
    // Tracking.
    contract::<endpoints::TrackingTrack>("tracking.track"),
    contract::<endpoints::TrackingLineage>("tracking.lineage"),
    contract::<endpoints::TrackingOverview>("tracking.overview"),
    contract::<endpoints::TrackingAnnotations>("tracking.annotations.read"),
    contract::<endpoints::TrackingAnnotationsMutate>("tracking.annotations.write"),
    contract::<endpoints::TrackingResolve>("tracking.resolve"),
    contract::<endpoints::TrackingTrails>("tracking.trails"),
    contract::<endpoints::TrackingSeries>("tracking.series"),
    contract::<endpoints::TrackingSeriesBatch>("tracking.series_batch"),
    contract::<endpoints::TrackingBand>("tracking.band"),
    // Display state.
    contract::<endpoints::LegacyDisplayChannels>("display.channels"),
    contract::<endpoints::LegacyDisplayChannelEdit>("display.channel_edit"),
    contract::<endpoints::LegacyDisplayLayerAdd>("display.layer_add"),
    contract::<endpoints::LegacyDisplayLayersState>("display.layers_state"),
    contract::<endpoints::LegacyDisplayLayerRemove>("display.layer_remove"),
    contract::<endpoints::LegacyDisplayLayerVisibility>("display.layer_visibility"),
    contract::<endpoints::LegacyDisplayLayerOrder>("display.layer_order"),
    contract::<endpoints::LegacyDisplayLayerTransform>("display.layer_transform"),
    contract::<endpoints::GetSceneSettings>("display.settings"),
    contract::<endpoints::SetSceneSettings>("display.settings_edit"),
    // Explicitly imported, dataset-bound physical surfaces, separate from QuPath ROIs.
    contract::<endpoints::LegacyPhysicalObjectsList>("physical_objects.list"),
    contract::<endpoints::LegacyPhysicalObjectsImport>("physical_objects.import"),
    contract::<endpoints::LegacyPhysicalObjectsClear>("physical_objects.clear"),
    contract::<endpoints::LegacyPhysicalObjectsDisplay>("physical_objects.display"),
    contract::<endpoints::LegacyPhysicalObjectsDelete>("physical_objects.delete"),
    // Annotations.
    contract::<endpoints::LegacyAnnotationsLayers>("annotations.layers"),
    contract::<endpoints::LegacyAnnotationsLayerCreate>("annotations.layer_create"),
    contract::<endpoints::LegacyAnnotationsProjection>("annotations.projection"),
    contract::<endpoints::LegacyLandmarksSurfacePick>("landmarks.surface_pick"),
    contract::<endpoints::LegacyAnnotationsRoiTables>("annotations.roi_tables"),
    contract::<endpoints::LegacyAnnotationsRoiImport>("annotations.roi_import"),
    contract::<endpoints::LegacyAnnotationsLayer>("annotations.layer"),
    contract::<endpoints::LegacyAnnotationsAdd>("annotations.add"),
    contract::<endpoints::LegacyAnnotationsLayerDelete>("annotations.layer_delete"),
    contract::<endpoints::LegacyAnnotationsGeojsonExport>("annotations.geojson_export"),
    contract::<endpoints::LegacyAnnotationsGeojsonImport>("annotations.geojson_import"),
    contract::<endpoints::LegacyAnnotationsStateReplace>("annotations.state_replace"),
    contract::<endpoints::LegacyDisplayAnnotationVisibility>("display.annotation_visibility"),
    contract::<endpoints::LegacyAnnotationsSave>("annotations.save"),
    contract::<endpoints::LegacyAnnotationsSaveTo>("annotations.save_to"),
    contract::<endpoints::LegacyAnnotationsSaveRoi>("annotations.save_roi"),
    contract::<endpoints::LegacyAnnotationsRenest>("annotations.renest"),
    contract::<endpoints::LegacyAnnotationsUpdate>("annotations.update"),
    contract::<endpoints::LegacyAnnotationsDelete>("annotations.delete"),
    contract::<endpoints::LegacyAnnotationsDetach>("annotations.detach"),
    // Browser (WebGPU) rendering.
    contract::<endpoints::LegacyPortableScene>("portable.scene"),
    contract::<endpoints::LegacyPortablePlan>("portable.plan"),
    contract::<endpoints::LegacyPortableSourcePlan>("portable.source_plan"),
    contract::<endpoints::LegacyPortableRays>("portable.rays"),
    contract::<endpoints::LegacyPortableChunks>("portable.chunks"),
    contract::<endpoints::LegacyPortableSourceChunks>("portable.source_chunks"),
];

/// The operation a request performs, by method and the router's matched route pattern.
/// `HEAD` is answered by `GET` handlers and is classified as the `GET` operation.
pub fn lookup(method: &str, matched_path: &str) -> Option<&'static Operation> {
    let method = if method == "HEAD" { "GET" } else { method };
    OPERATIONS
        .iter()
        .find(|operation| operation.method == method && operation.path == matched_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::AccessClass::{Public, Read};
    use std::collections::BTreeSet;

    /// `(method, path)` of every route `app_router` registers, read from its source so a route
    /// added there without a policy entry fails here rather than only at run time.
    fn router_routes() -> BTreeSet<(String, String)> {
        let source = include_str!("main.rs");
        let start = source.find("fn app_router(").expect("app_router exists");
        let end = start
            + source[start..]
                .find(".route_layer(")
                .expect("gate layer exists");
        let body = &source[start..end];
        assert!(
            !body.contains(".route("),
            "app_router must register API paths through contract_route"
        );
        assert!(
            !body.contains("\"/v1/"),
            "app_router contains an independent /v1 path literal"
        );
        let mut routes = BTreeSet::new();
        let mut rest = body;
        const CONTRACT_PREFIX: &str = ".contract_route::<endpoints::";
        while let Some(start) = rest.find(CONTRACT_PREFIX) {
            rest = &rest[start + CONTRACT_PREFIX.len()..];
            let marker_end = rest.find('>').expect("contract route marker");
            let marker = &rest[..marker_end];
            let route = endpoints::inventory()
                .find(|route| route.marker == marker)
                .unwrap_or_else(|| panic!("undeclared contract route marker: {marker}"));
            let call = &rest[marker_end + 1..];
            let open = call.find('(').expect("contract route handler");
            let mut depth = 1;
            let close = call[open + 1..]
                .bytes()
                .position(|byte| {
                    match byte {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .expect("balanced contract route handler");
            let handler = &call[open + 1..open + 1 + close];
            let mut methods = BTreeSet::new();
            for (method, token) in [
                ("GET", "get("),
                ("POST", "post("),
                ("PUT", "put("),
                ("PATCH", "patch("),
                ("DELETE", "delete("),
            ] {
                if handler.match_indices(token).any(|(found, _)| {
                    handler[..found]
                        .chars()
                        .last()
                        .is_none_or(|c| !c.is_alphanumeric() && c != '_')
                }) {
                    methods.insert(method);
                }
            }
            assert!(
                methods.contains(route.method.as_str()),
                "contract route {marker} does not register its declared method"
            );
            for method in methods {
                assert!(
                    endpoints::inventory().any(|candidate| {
                        candidate.method.as_str() == method && candidate.path == route.path
                    }),
                    "{method} {} has no RouteContract",
                    route.path
                );
                routes.insert((method.to_owned(), route.path.to_owned()));
            }
            rest = &rest[marker_end + 1..];
        }
        routes
    }

    #[test]
    fn the_policy_and_the_router_name_the_same_operations() {
        let routes = router_routes();
        assert!(routes.len() > 190, "parsed only {} routes", routes.len());
        let policy: BTreeSet<(String, String)> = OPERATIONS
            .iter()
            .map(|op| (op.method.to_owned(), op.path.to_owned()))
            .collect();
        let unlisted: Vec<_> = routes.difference(&policy).collect();
        assert!(
            unlisted.is_empty(),
            "routes without a policy entry: {unlisted:?}"
        );
        let stale: Vec<_> = policy.difference(&routes).collect();
        assert!(
            stale.is_empty(),
            "policy entries without a route: {stale:?}"
        );
        assert_eq!(policy.len(), OPERATIONS.len(), "duplicate policy entries");
        let names: BTreeSet<_> = OPERATIONS.iter().map(|op| op.name).collect();
        assert_eq!(names.len(), OPERATIONS.len(), "duplicate operation names");
        let inventory: BTreeSet<_> = endpoints::inventory()
            .map(|route| (route.method.as_str().to_owned(), route.path.to_owned()))
            .collect();
        assert_eq!(inventory, policy, "route inventory and policy drifted");
        assert_eq!(
            inventory.len(),
            endpoints::inventory().count(),
            "duplicate route contracts"
        );

        let policy_source = include_str!("access_policy.rs");
        let start = policy_source.find("pub const OPERATIONS").unwrap();
        let end = start + policy_source[start..].find("];").unwrap();
        assert!(
            !policy_source[start..end].contains("\"/v"),
            "access policy contains an independent versioned path literal"
        );
    }

    #[test]
    fn read_only_accounts_never_change_data_or_run_jobs() {
        for operation in OPERATIONS {
            let changes = matches!(operation.access, Write | Jobs);
            assert_eq!(
                operation.access.permits(true),
                !changes,
                "{}",
                operation.name
            );
            assert!(operation.access.permits(false), "{}", operation.name);
            // A GET must not be able to change anything.
            if operation.method == "GET" {
                assert!(
                    matches!(operation.access, Public | Read),
                    "{} is a GET classified {:?}",
                    operation.name,
                    operation.access
                );
            }
        }
        for name in ["jobs.submit", "jobs.retry", "jobs.cancel", "jobs.clear"] {
            let operation = OPERATIONS.iter().find(|op| op.name == name).unwrap();
            assert_eq!(operation.access, Jobs);
            assert!(operation.audited);
        }
        assert_eq!(
            lookup("HEAD", "/v1/datasets").unwrap().name,
            "datasets.list"
        );
        assert!(lookup("POST", "/v1/datasets").is_none());
    }

    #[test]
    fn declared_route_inventory_and_access_policy_agree() {
        for route in endpoints::inventory() {
            let operation = lookup(route.method.as_str(), route.path)
                .unwrap_or_else(|| panic!("declared route missing from policy: {}", route.path));
            assert_eq!(operation.access, route.access, "{}", route.path);
        }
    }
}
