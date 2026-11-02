use crate::transport::core::{
    empty_route_path, encode_path, job_route_path, route_path, websocket_target,
};
use newvolim_api_contracts::domains::jobs as endpoints;
use newvolim_protocol::OrthogonalPlane;

pub(crate) fn jobs_url(origin: &str) -> String {
    empty_route_path::<endpoints::ListJobs>(origin)
}

pub(crate) fn completed_jobs_url(origin: &str) -> String {
    format!("{}/completed", jobs_url(origin))
}

pub(crate) fn job_label_preview_url(origin: &str, id: &str) -> String {
    job_route_path::<endpoints::JobsPreview>(origin, id)
}

pub(crate) fn job_label_preview_tile_url(
    origin: &str,
    id: &str,
    level: u32,
    tile_x: u32,
    tile_y: u32,
    generation: u64,
    z: u32,
) -> String {
    format!(
        "{}?v={generation}&opacity=1&z={z}",
        route_path::<endpoints::JobsPreviewTile>(
            origin,
            &endpoints::JobPreviewTilePath {
                id: id.into(),
                level: level as usize,
                tile_x,
                tile_y
            },
        )
    )
}

pub(crate) fn job_label_preview_plane_tile_url(
    origin: &str,
    id: &str,
    plane: OrthogonalPlane,
    level: u32,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    generation: u64,
) -> String {
    format!(
        "{}?v={generation}&opacity=1",
        route_path::<endpoints::JobsPreviewPlaneTile>(
            origin,
            &endpoints::JobPreviewPlaneTilePath {
                id: id.into(),
                plane: plane.route_token().into(),
                level: level as usize,
                cut,
                tile_u,
                tile_v
            },
        )
    )
}

pub(crate) fn jobs_socket_url(origin: &str) -> String {
    let empty = newvolim_protocol::NoParameters {};
    websocket_target::<endpoints::JobsProjections>(origin, &empty, &empty)
        .expect("job WebSocket route")
        .to_string()
}

pub(crate) fn job_projection_url(origin: &str) -> String {
    let path = newvolim_api_contracts::render_path::<endpoints::JobProjection>(
        &newvolim_protocol::NoParameters {},
    )
    .expect("parameter-free projection route");
    format!("{}{path}", origin.trim_end_matches('/'))
}

pub(crate) fn job_url(origin: &str, id: &str) -> String {
    format!("{}/{}", jobs_url(origin), encode_path(id))
}

pub(crate) fn job_action_url(origin: &str, id: &str, action: &str) -> String {
    format!("{}/{action}", job_url(origin, id))
}

pub(crate) fn job_progress_url(origin: &str, id: &str) -> String {
    format!("{}/progress", job_url(origin, id))
}

pub(crate) fn job_artifact_url(origin: &str, id: &str, name: &str) -> String {
    route_path::<endpoints::JobsArtifact>(
        origin,
        &endpoints::JobArtifactPath {
            id: id.into(),
            name: name.into(),
        },
    )
}

pub(crate) fn job_events_url(origin: &str, id: &str, since: u64, limit: usize) -> String {
    format!("{}/events?since={since}&limit={limit}", job_url(origin, id))
}

pub(crate) fn job_log_url(
    origin: &str,
    id: &str,
    stream: &str,
    offset: u64,
    limit: usize,
) -> String {
    format!(
        "{}/{stream}?offset={offset}&limit={limit}",
        job_url(origin, id)
    )
}

pub(crate) fn job_definitions_url(origin: &str) -> String {
    empty_route_path::<endpoints::JobDefinitions>(origin)
}

pub(crate) fn job_compatibility_url(origin: &str) -> String {
    let path = newvolim_api_contracts::render_path::<endpoints::JobsCompatibility>(
        &newvolim_protocol::NoParameters {},
    )
    .expect("parameter-free compatibility route");
    format!("{}{path}", origin.trim_end_matches('/'))
}

pub(crate) fn compatible_job_definitions_url(origin: &str) -> String {
    empty_route_path::<endpoints::CompatibleJobDefinitionsRoute>(origin)
}

pub(crate) fn job_launch_drafts_url(origin: &str) -> String {
    empty_route_path::<endpoints::CreateJobLaunchDraft>(origin)
}

pub(crate) fn job_launch_draft_url(origin: &str, id: &str) -> String {
    format!("{}/{}", job_launch_drafts_url(origin), encode_path(id))
}

pub(crate) fn job_batches_url(origin: &str) -> String {
    empty_route_path::<endpoints::SubmitJobBatch>(origin)
}

pub(crate) fn job_output_roots_url(origin: &str) -> String {
    empty_route_path::<endpoints::JobsOutputRoots>(origin)
}

pub(crate) fn models_url(origin: &str) -> String {
    empty_route_path::<endpoints::ModelsList>(origin)
}

pub(crate) fn model_aliases_url(origin: &str) -> String {
    empty_route_path::<endpoints::ModelsAliasSet>(origin)
}

pub(crate) fn model_archive_url(origin: &str, model_id: &str, revision_id: &str) -> String {
    route_path::<endpoints::ModelsArchiveSet>(
        origin,
        &endpoints::ModelRevisionPath {
            model_id: model_id.into(),
            revision_id: revision_id.into(),
        },
    )
}
