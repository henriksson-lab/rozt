use crate::http::limits::MAX_SOCKET_REQUEST_BYTES;
use axum::extract::ws::WebSocket;
use axum::{
    extract::{State, WebSocketUpgrade},
    response::{IntoResponse, Response},
    Json,
};
use newvolim_protocol::{JobOutputRootSummary, JobSummary};

use crate::http::error::{canonical_internal, CanonicalApiError};
use crate::jobs::application::capabilities::{
    JobDiscoveryService, JobProjectionService, JobQueryService,
};
use newvolim_api_contracts::domains::jobs as endpoints;

pub(crate) async fn job_output_roots(
    State(discovery): State<JobDiscoveryService>,
) -> Json<Vec<JobOutputRootSummary>> {
    Json(discovery.output_roots())
}

pub(crate) async fn list_jobs(
    State(jobs): State<JobQueryService>,
) -> Result<Json<Vec<JobSummary>>, CanonicalApiError> {
    jobs.list().map(Json).map_err(canonical_internal)
}

pub(crate) async fn job_projection(
    State(projections): State<JobProjectionService>,
) -> Result<Json<newvolim_protocol::JobProjectionEvent>, CanonicalApiError> {
    projections.current().map(Json).map_err(canonical_internal)
}

pub(crate) async fn job_projection_notifications(
    upgrade: WebSocketUpgrade,
    State(projections): State<JobProjectionService>,
) -> Response {
    upgrade
        .on_upgrade(move |socket| serve_job_projection_notifications(socket, projections))
        .into_response()
}

async fn serve_job_projection_notifications(
    mut socket: WebSocket,
    projections: JobProjectionService,
) {
    use crate::http::websocket::{receive_ws, send_ws_text, InboundWebSocket};
    let mut changes = projections.subscribe();
    let Ok(initial) = projections.current() else {
        return;
    };
    if send_ws_text::<endpoints::JobsProjections>(&mut socket, &initial)
        .await
        .is_err()
    {
        return;
    }
    loop {
        let event = tokio::select! {
            message = receive_ws::<endpoints::JobsProjections>(&mut socket, MAX_SOCKET_REQUEST_BYTES) => match message {
                None | Some(Err(_)) | Some(Ok(InboundWebSocket::Closed)) => break,
                _ => None,
            },
            event = changes.recv() => match event {
                Ok(event) => Some(event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => projections.current().ok(),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        };
        let Some(event) = event else { continue };
        if send_ws_text::<endpoints::JobsProjections>(&mut socket, &event)
            .await
            .is_err()
        {
            break;
        }
    }
}
