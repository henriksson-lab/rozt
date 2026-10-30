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

use newvolim_protocol::AccessClass::{self, Jobs, Public, Read, View, Write};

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
    op(
        "POST",
        "/v1/datasets/{dataset}/vessel-tracing/preview",
        "vessel_tracing.preview",
        Read,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/layers/{layer}/placement",
        "display.layer_placement",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/layers/restore",
        "display.comparison_restore",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/instance-overlays",
        "display.instance_overlays",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations/instances",
        "annotations.instance_sources",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations/instance-owners",
        "annotations.instance_owners",
        Read,
    ),
    // Service and sign-in.
    op("GET", "/health", "health", Public),
    op("GET", "/v1/auth/session", "auth.session", Public),
    op("POST", "/v1/auth/login", "auth.login", Public),
    op("POST", "/v1/auth/guest", "auth.guest", Public),
    op("POST", "/v1/auth/logout", "auth.logout", Read),
    op("GET", "/v1/auth/policy", "auth.policy", Read),
    // Installed model metadata contains no server paths or executable arguments.
    op("GET", "/v1/models", "models.list", Read),
    op("POST", "/v1/model-aliases", "models.alias.set", Write),
    op(
        "POST",
        "/v1/models/{model_id}/revisions/{revision_id}/archive",
        "models.archive.set",
        Write,
    ),
    op(
        "GET",
        "/v1/models/{model_id}/revisions/{revision_id}/artifacts/{role}",
        "models.preview_artifact",
        Read,
    ),
    op(
        "GET",
        "/v1/annotation-snapshots/{id}",
        "annotation_snapshots.get",
        Read,
    ),
    // Rendering.
    op("POST", "/v1/frame", "frame.render", Read),
    op("GET", "/v1/frames", "frame.socket", Read),
    // Dataset discovery.
    op("GET", "/v1/datasets", "datasets.list", Read),
    op(
        "POST",
        "/v1/datasets/{dataset}/invalidate",
        "datasets.invalidate",
        Write,
    ),
    op("GET", "/v1/datasets/rescan", "datasets.scan_status", Read),
    op("POST", "/v1/datasets/rescan", "datasets.rescan", Write),
    op(
        "GET",
        "/v1/catalog/sources/{source}/directories",
        "catalog.directories.list",
        Read,
    ),
    op(
        "POST",
        "/v1/catalog/directories",
        "catalog.directories.create",
        Write,
    ),
    op("POST", "/v1/catalog/move", "catalog.datasets.move", Write),
    op(
        "POST",
        "/v1/datasets/metadata/refresh",
        "datasets.metadata.refresh",
        Read,
    ),
    op(
        "PATCH",
        "/v1/datasets/metadata",
        "datasets.metadata.patch",
        Write,
    ),
    op("GET", "/v1/collections", "collections.list", Read),
    op(
        "POST",
        "/v1/collections/rescan",
        "collections.rescan",
        Write,
    ),
    op("GET", "/v1/collections/{id}", "collections.get", Read),
    op(
        "POST",
        "/v1/collections/{id}/refresh-metadata",
        "collections.refresh_metadata",
        Write,
    ),
    op(
        "GET",
        "/v1/collections/{id}/embeddings/{embedding_id}",
        "collections.embedding",
        Read,
    ),
    op(
        "POST",
        "/v1/collections/{id}/query/embedding",
        "collections.query_embedding",
        Read,
    ),
    op(
        "POST",
        "/v1/collections/{id}/query/histogram",
        "collections.query_histogram",
        Read,
    ),
    op(
        "POST",
        "/v1/collections/{id}/query/objects",
        "collections.lookup_objects",
        Read,
    ),
    op(
        "GET",
        "/v1/collections/{id}/object-crop",
        "collections.object_crop",
        Read,
    ),
    op("GET", "/v1/plates", "plates.list", Read),
    op("GET", "/v1/plates/{id}", "plates.detail", Read),
    op(
        "GET",
        "/v1/datasets/{dataset}/thumbnail",
        "datasets.thumbnail",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/image",
        "dataset.image_descriptor",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/image-group",
        "dataset.image_group",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/metadata",
        "dataset.metadata.get",
        Read,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/metadata",
        "dataset.metadata.replace",
        Write,
    ),
    // Jobs.
    op("GET", "/v1/job-definitions", "jobs.definitions", Read),
    op("GET", "/v2/job-definitions", "jobs.definitions_v2", Read),
    op(
        "POST",
        "/v2/job-definitions/compatibility",
        "jobs.compatibility",
        Read,
    ),
    op(
        "POST",
        "/v2/job-definitions/compatible",
        "jobs.compatible_definitions",
        Read,
    ),
    op("POST", "/v2/job-launch-drafts", "jobs.drafts.create", Jobs),
    op("GET", "/v2/job-launch-drafts/{id}", "jobs.drafts.get", Read),
    op(
        "PATCH",
        "/v2/job-launch-drafts/{id}",
        "jobs.drafts.patch",
        Jobs,
    ),
    op(
        "DELETE",
        "/v2/job-launch-drafts/{id}",
        "jobs.drafts.delete",
        Jobs,
    ),
    op("POST", "/v2/job-batches", "jobs.batch.submit", Jobs),
    op("GET", "/v2/job-batches/{id}", "jobs.batch.get", Read),
    op(
        "POST",
        "/v2/job-batches/{id}/cancel",
        "jobs.batch.cancel",
        Jobs,
    ),
    op("GET", "/v1/job-output-roots", "jobs.output_roots", Read),
    op("POST", "/v1/uploads", "uploads.create", Jobs),
    op("GET", "/v1/uploads/{id}", "uploads.status", Read),
    op("DELETE", "/v1/uploads/{id}", "uploads.delete", Jobs),
    op(
        "POST",
        "/v1/uploads/{id}/complete",
        "uploads.complete",
        Jobs,
    ),
    op(
        "PUT",
        "/v1/uploads/{id}/files/{index}",
        "uploads.append",
        Jobs,
    ),
    op("GET", "/v1/jobs", "jobs.list", Read),
    op("POST", "/v1/jobs", "jobs.submit", Jobs),
    op("GET", "/v1/jobs/notifications", "jobs.notifications", Read),
    op("DELETE", "/v1/jobs/completed", "jobs.clear_completed", Jobs),
    op("GET", "/v1/jobs/{id}", "jobs.detail", Read),
    op("DELETE", "/v1/jobs/{id}", "jobs.clear", Jobs),
    op("GET", "/v1/jobs/{id}/progress", "jobs.progress", Read),
    op("GET", "/v1/jobs/{id}/events", "jobs.events", Read),
    op("GET", "/v1/jobs/{id}/stdout", "jobs.stdout", Read),
    op("GET", "/v1/jobs/{id}/stderr", "jobs.stderr", Read),
    op(
        "GET",
        "/v1/jobs/{id}/artifacts/{name}",
        "jobs.artifact",
        Read,
    ),
    op("POST", "/v1/jobs/{id}/cancel", "jobs.cancel", Jobs),
    op("POST", "/v1/jobs/{id}/pause", "jobs.pause", Jobs),
    op("POST", "/v1/jobs/{id}/resume", "jobs.resume", Jobs),
    op("POST", "/v1/jobs/{id}/approve", "jobs.approve", Jobs),
    op("POST", "/v1/jobs/{id}/reject", "jobs.reject", Jobs),
    op("GET", "/v1/jobs/{id}/preview", "jobs.preview", Read),
    op(
        "GET",
        "/v1/jobs/{id}/preview/tiles/xy/{level}/{tile_x}/{tile_y}",
        "jobs.preview_tile",
        Read,
    ),
    op(
        "GET",
        "/v1/jobs/{id}/preview/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}",
        "jobs.preview_plane_tile",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotation-snapshots",
        "annotation_snapshots.list",
        Read,
    ),
    op(
        "POST",
        "/v1/jobs/{id}/retry-cleanup",
        "jobs.retry_cleanup",
        Jobs,
    ),
    op("POST", "/v1/jobs/{id}/retry", "jobs.retry", Jobs),
    // Image data.
    op(
        "GET",
        "/v1/datasets/{dataset}/zarr/{*asset}",
        "dataset.zarr",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tiles/xy/{level}/{tile_x}/{tile_y}",
        "dataset.tile",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}",
        "dataset.plane_tile",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/features",
        "dataset.features",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotation-snapshots",
        "annotation_snapshots.create",
        Write,
    ),
    op("GET", "/v1/datasets/{dataset}/movies", "movies.list", Read),
    op(
        "POST",
        "/v1/datasets/{dataset}/movies",
        "movies.create",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/movies/{id}",
        "movies.get",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/movies/{id}/keyframes/{keyframe}/thumbnail",
        "movies.thumbnail",
        Read,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/movies/{id}",
        "movies.update",
        Write,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/movies/{id}",
        "movies.delete",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/bookmarks",
        "bookmarks.list",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/bookmarks",
        "bookmarks.create",
        View,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/bookmarks/{id}",
        "bookmarks.get",
        Read,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/bookmarks/{id}",
        "bookmarks.update",
        View,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/bookmarks/{id}",
        "bookmarks.delete",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/bookmarks/{id}/shares",
        "bookmarks.share",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/shared-views",
        "shared_views.create",
        View,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/shared-views",
        "shared_views.list",
        Read,
    ),
    op("GET", "/v1/shared-views/{token}", "shared_views.get", Read),
    op(
        "DELETE",
        "/v1/shared-views/{token}",
        "shared_views.revoke",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/tracking/{objects}/edits",
        "tracking.edit",
        Write,
    ),
    unaudited(op(
        "POST",
        "/v1/datasets/{dataset}/labels/{label}/paint",
        "labels.paint",
        Write,
    )),
    op(
        "GET",
        "/v1/datasets/{dataset}/regions",
        "dataset.regions",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/profile/{plane}",
        "dataset.plane_profile",
        Read,
    ),
    // Interactive SAM segmentation: changes label data, so never read-only.
    unaudited(op(
        "POST",
        "/v1/datasets/{dataset}/sam/preview",
        "sam.preview",
        Write,
    )),
    unaudited(op(
        "GET",
        "/v1/datasets/{dataset}/sam/work-areas",
        "sam.work_area_list",
        Read,
    )),
    unaudited(op(
        "POST",
        "/v1/datasets/{dataset}/sam/work-areas",
        "sam.work_area_create",
        Write,
    )),
    unaudited(op(
        "GET",
        "/v1/datasets/{dataset}/sam/work-areas/{id}",
        "sam.work_area_read",
        Read,
    )),
    unaudited(op(
        "PATCH",
        "/v1/datasets/{dataset}/sam/work-areas/{id}",
        "sam.work_area_edit",
        Write,
    )),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/sam/work-areas/{id}",
        "sam.work_area_delete",
        Write,
    ),
    unaudited(op(
        "GET",
        "/v1/datasets/{dataset}/sam/work-areas/{id}/preview",
        "sam.work_area_preview",
        Read,
    )),
    unaudited(op(
        "DELETE",
        "/v1/datasets/{dataset}/sam/work-areas/{id}/prompts",
        "sam.work_area_clear",
        Write,
    )),
    unaudited(op(
        "POST",
        "/v1/datasets/{dataset}/sam/mask-sessions",
        "sam.mask_session_create",
        Write,
    )),
    unaudited(op(
        "PATCH",
        "/v1/datasets/{dataset}/sam/mask-sessions/{id}",
        "sam.mask_session_edit",
        Write,
    )),
    unaudited(op(
        "DELETE",
        "/v1/datasets/{dataset}/sam/mask-sessions/{id}",
        "sam.mask_session_delete",
        Write,
    )),
    op(
        "POST",
        "/v1/datasets/{dataset}/sam/accept",
        "sam.accept",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/sam/propagations",
        "sam.propagation_start",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/sam/propagations/{id}",
        "sam.propagation_status",
        Read,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/sam/propagations/{id}",
        "sam.propagation_cancel",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/sam/propagations/{id}/slices/{z}",
        "sam.propagation_slice",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/sam/propagations/{id}/correct",
        "sam.propagation_correct",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/sam/propagations/{id}/commit",
        "sam.propagation_commit",
        Write,
    ),
    // Labels and objects.
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/tiles/xy/{level}/{tile_x}/{tile_y}",
        "labels.tile",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/tiles/{plane}/{level}/{cut}/{tile_u}/{tile_v}",
        "labels.plane_tile",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/raw/{plane}/{level}/{cut}/{tile_u}/{tile_v}",
        "labels.raw_plane_tile",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/value",
        "labels.value",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/review",
        "labels.review",
        Read,
    ),
    op(
        "PATCH",
        "/v1/datasets/{dataset}/labels/{label}/review",
        "labels.review_edit",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/review/{id}",
        "labels.review_item",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/segment-map",
        "labels.segment_map",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/labels/{label}/segment-map/merge",
        "labels.segment_map_merge",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/labels/{label}/segment-map/undo",
        "labels.segment_map_undo",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/labels/{label}/segment-map/redo",
        "labels.segment_map_redo",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/labels/{label}/segment-map/split",
        "labels.segment_map_split",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/labels/{label}/segment-map/detach",
        "labels.segment_map_detach",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/labels/{label}/segment-map/segments/{segment}",
        "labels.segment_info",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/objects/{objects}",
        "objects.query",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/objects/{objects}/rows/{row}",
        "objects.row",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/objects/{objects}/items/{id}",
        "objects.item",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/objects/{objects}/review",
        "objects.review",
        Read,
    ),
    op(
        "PATCH",
        "/v1/datasets/{dataset}/objects/{objects}/review",
        "objects.review_edit",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/objects/{objects}/review/from-gate",
        "objects.review_from_gate",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/objects/{objects}/gate/plot",
        "objects.gate_plot",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/objects/{objects}/gate/evaluate",
        "objects.gate_evaluate",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/objects/{objects}/export",
        "objects.export",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/objects-3d",
        "objects.markers_3d",
        Read,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/segmentations/{name}",
        "segmentations.trash",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/segmentations/trash",
        "segmentations.trash_list",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/segmentations/trash/{id}/restore",
        "segmentations.restore",
        Write,
    ),
    // Tracking.
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/tracks/{track}",
        "tracking.track",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/lineage/{track}",
        "tracking.lineage",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/overview",
        "tracking.overview",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/annotations",
        "tracking.annotations.read",
        Read,
    ),
    op(
        "PATCH",
        "/v1/datasets/{dataset}/tracking/{objects}/annotations",
        "tracking.annotations.write",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/resolve/{id}",
        "tracking.resolve",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/trails",
        "tracking.trails",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/series",
        "tracking.series",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/tracking/{objects}/series-batch",
        "tracking.series_batch",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/tracking/{objects}/band",
        "tracking.band",
        Read,
    ),
    // Display state.
    op(
        "GET",
        "/v1/datasets/{dataset}/channels",
        "display.channels",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/channels",
        "display.channel_edit",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/layers",
        "display.layer_add",
        View,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/layers/state",
        "display.layers_state",
        View,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/layers/{layer}",
        "display.layer_remove",
        View,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/layers/{layer}/visibility",
        "display.layer_visibility",
        View,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/layers/{layer}/order",
        "display.layer_order",
        View,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/layers/{layer}/transform",
        "display.layer_transform",
        View,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/settings",
        "display.settings",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/settings",
        "display.settings_edit",
        View,
    ),
    // Explicitly imported, dataset-bound physical surfaces, separate from QuPath ROIs.
    op(
        "GET",
        "/v1/datasets/{dataset}/physical-objects",
        "physical_objects.list",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/physical-objects",
        "physical_objects.import",
        Write,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/physical-objects",
        "physical_objects.clear",
        Write,
    ),
    op(
        "PATCH",
        "/v1/datasets/{dataset}/physical-objects/{id}",
        "physical_objects.display",
        Write,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/physical-objects/{id}",
        "physical_objects.delete",
        Write,
    ),
    // Annotations.
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations",
        "annotations.layers",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations",
        "annotations.layer_create",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations/projection",
        "annotations.projection",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/landmarks/surface-pick",
        "landmarks.surface_pick",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations/roi-tables",
        "annotations.roi_tables",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/roi-tables/{name}",
        "annotations.roi_import",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations/{layer}",
        "annotations.layer",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/{layer}",
        "annotations.add",
        Write,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/annotations/{layer}",
        "annotations.layer_delete",
        Write,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/annotations/{layer}/geojson",
        "annotations.geojson_export",
        Read,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/annotations/{layer}/geojson",
        "annotations.geojson_import",
        Write,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/annotations/{layer}/state",
        "annotations.state_replace",
        Write,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/annotations/{layer}/visibility",
        "display.annotation_visibility",
        View,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/{layer}/save",
        "annotations.save",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/{layer}/save-to",
        "annotations.save_to",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/{layer}/save-roi",
        "annotations.save_roi",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/{layer}/renest",
        "annotations.renest",
        Write,
    ),
    op(
        "PUT",
        "/v1/datasets/{dataset}/annotations/{layer}/{id}",
        "annotations.update",
        Write,
    ),
    op(
        "DELETE",
        "/v1/datasets/{dataset}/annotations/{layer}/{id}",
        "annotations.delete",
        Write,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/annotations/{layer}/{id}/detach",
        "annotations.detach",
        Write,
    ),
    // Browser (WebGPU) rendering.
    op(
        "GET",
        "/v1/datasets/{dataset}/portable/scene",
        "portable.scene",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/portable/plan",
        "portable.plan",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/portable/source-plan",
        "portable.source_plan",
        Read,
    ),
    op(
        "GET",
        "/v1/datasets/{dataset}/portable/rays",
        "portable.rays",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/portable/chunks",
        "portable.chunks",
        Read,
    ),
    op(
        "POST",
        "/v1/datasets/{dataset}/portable/source-chunks",
        "portable.source_chunks",
        Read,
    ),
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
        let mut routes = BTreeSet::new();
        let mut rest = body;
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            // The call's arguments run to its matching close parenthesis.
            let mut depth = 1;
            let mut close = 0;
            for (index, byte) in rest.bytes().enumerate() {
                match byte {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = index;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let call = &rest[..close];
            let path = call
                .split('"')
                .nth(1)
                .expect("route path literal")
                .to_owned();
            let handlers = &call[call.find(',').expect("route handler")..];
            for (method, token) in [
                ("GET", "get("),
                ("POST", "post("),
                ("PUT", "put("),
                ("PATCH", "patch("),
                ("DELETE", "delete("),
            ] {
                let mut search = handlers;
                while let Some(found) = search.find(token) {
                    let before = search[..found].chars().last();
                    if before.is_none_or(|c| !c.is_alphanumeric() && c != '_') {
                        routes.insert((method.to_owned(), path.clone()));
                    }
                    search = &search[found + token.len()..];
                }
            }
            rest = &rest[close..];
        }
        routes
    }

    #[test]
    fn the_policy_and_the_router_name_the_same_operations() {
        let routes = router_routes();
        assert!(routes.len() > 80, "parsed only {} routes", routes.len());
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
}
