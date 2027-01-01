use axum::Json;

pub(crate) async fn health() -> Json<rozt_protocol::HealthResponse> {
    Json(rozt_protocol::HealthResponse {
        status: "ok".into(),
    })
}
