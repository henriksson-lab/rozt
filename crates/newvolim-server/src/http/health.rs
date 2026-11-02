use axum::Json;

pub(crate) async fn health() -> Json<newvolim_protocol::HealthResponse> {
    Json(newvolim_protocol::HealthResponse {
        status: "ok".into(),
    })
}
