use crate::http::limits::MAX_SOCKET_REQUEST_BYTES;
use axum::extract::ws::WebSocket;
use axum::{
    extract::{State, WebSocketUpgrade},
    response::{IntoResponse, Response},
    Json,
};
use newvolim_protocol::{JobOutputRootSummary, JobSummary};

use crate::http::error::{canonical_internal, CanonicalApiError};
use crate::jobs::application::context::JobApplicationContext;
use crate::jobs::store::owner::JobStore;
use newvolim_api_contracts::endpoints;

pub(crate) async fn job_output_roots(
    State(state): State<JobApplicationContext>,
) -> Json<Vec<JobOutputRootSummary>> {
    Json(state.jobs.output_roots())
}

pub(crate) async fn list_jobs(
    State(state): State<JobApplicationContext>,
) -> Result<Json<Vec<JobSummary>>, CanonicalApiError> {
    crate::jobs::application::store_service::JobApplicationStore::new(state.jobs.clone())
        .list()
        .map(Json)
        .map_err(canonical_internal)
}

pub(crate) async fn job_projection(
    State(state): State<JobApplicationContext>,
) -> Result<Json<newvolim_protocol::JobProjectionEvent>, CanonicalApiError> {
    state
        .jobs
        .job_projection()
        .map(Json)
        .map_err(canonical_internal)
}

pub(crate) async fn job_projection_notifications(
    upgrade: WebSocketUpgrade,
    State(state): State<JobApplicationContext>,
) -> Response {
    upgrade
        .on_upgrade(move |socket| serve_job_projection_notifications(socket, state.jobs))
        .into_response()
}

async fn serve_job_projection_notifications(mut socket: WebSocket, jobs: JobStore) {
    use crate::http::websocket::{receive_ws, send_ws_text, InboundWebSocket};
    let mut changes = jobs.subscribe_projection();
    let Ok(initial) = jobs.job_projection() else {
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
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => jobs.job_projection().ok(),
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
