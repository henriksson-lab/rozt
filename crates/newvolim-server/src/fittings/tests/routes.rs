//! Endpoint tests for fittings (included from `tests.rs`).

use super::*;
use crate::fittings::FittingStore;
use super::search_status_route_tests::send;
use newvolim_fitting::{api::{ArrangementList, FittingList, WriteReceipt}, Fitting};
use serde_json::{json, Value};

fn fitting_doc() -> Value {
    json!({
        "schema": "rozt.fitting/1",
        "id": "fit-1",
        "title": "Fixture fitting",
        "members": [
            {"id": "a", "datasetId": "A", "instanceId": "primary", "group": "1"},
            {"id": "b", "datasetId": "B", "group": "1"}
        ],
        "arrangements": [
            {"id": "best", "label": "Best", "kind": "best",
             "placements": [{"member": "b", "placement": {"translationXyz": [5, 0, 0]}}]},
            {"id": "q7-b", "label": "Q7 alternative B",
             "placements": [{"member": "b", "placement": {"translationXyz": [0, 5, 0]}}]}
        ],
        "linkSets": [{"id": "evidence", "label": "Evidence", "links": [
            {"id": "E1", "a": {"member": "a", "point": [0, 0, 0]}, "b": {"member": "b", "point": [1, 0, 0]}, "score": 0.9, "category": "confident"},
            {"id": "E2", "a": {"member": "a", "point": [1, 1, 0]}, "b": {"member": "b", "point": [2, 1, 0]}, "category": "candidate"}
        ]}],
        "search": {"source": "demo"},
        "questions": [{"question": "Q7", "alternatives": [{"alternative": "B", "arrangement": "q7-b"}]}],
        "metadata": {"run": "r1"}
    })
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> T {
    serde_json::from_slice(body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(body)))
}

fn fitting_app(base: &std::path::Path) -> axum::Router {
    let mut state = content_chunk_test_state(base);
    state.fittings = FittingStore::open(Some(base.join("state/fittings"))).unwrap();
    app_router(state, Vec::new(), None)
}

#[tokio::test]
async fn fitting_routes_publish_read_and_version() {
    let base = tempfile::tempdir().unwrap();
    let app = fitting_app(base.path());

    let (status, body) = send(&app, "PUT", "/v1/fittings/fit-1?expectedRevision=0", None, Some(fitting_doc())).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(parse::<WriteReceipt>(&body).revision, 1);

    // A second create guarded by expectedRevision=0 is a conflict.
    let (status, _) = send(&app, "PUT", "/v1/fittings/fit-1?expectedRevision=0", None, Some(fitting_doc())).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = send(&app, "GET", "/v1/fittings?dataset=B", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let list: FittingList = parse(&body);
    assert_eq!(list.fittings.len(), 1);
    assert_eq!(list.fittings[0].datasets, vec!["A".to_owned(), "B".to_owned()]);
    assert_eq!(list.fittings[0].questions[0].alternatives[0].arrangement, "q7-b");
    let (_, body) = send(&app, "GET", "/v1/fittings?dataset=none", None, None).await;
    assert!(parse::<FittingList>(&body).fittings.is_empty());
    let (_, body) = send(&app, "GET", "/v1/fittings?search=demo", None, None).await;
    assert_eq!(parse::<FittingList>(&body).fittings.len(), 1);

    // A user saves a hand pose; the agent reads it back.
    let (status, body) = send(&app, "PUT", "/v1/fittings/fit-1/arrangements/hand-1", None, Some(json!({
        "label": "My pose", "author": "user", "kind": "user",
        "placements": [{"member": "b", "placement": {"rotationXyzw": [0, 0, 0.7071067811865476, 0.7071067811865476], "translationXyz": [3, 4, 5]}}]
    }))).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(parse::<WriteReceipt>(&body).revision, 2);
    let (_, body) = send(&app, "GET", "/v1/fittings/fit-1/arrangements?author=user", None, None).await;
    let users: ArrangementList = parse(&body);
    assert_eq!(users.arrangements.len(), 1);
    assert_eq!(users.arrangements[0].id, "hand-1");
    assert!(users.arrangements[0].created_at_ms > 0);

    // A producer republish keeps the user's arrangement.
    let mut republished = fitting_doc();
    republished["title"] = json!("Republished");
    let (status, body) = send(&app, "PUT", "/v1/fittings/fit-1", None, Some(republished)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse::<WriteReceipt>(&body).revision, 3);
    let (_, body) = send(&app, "GET", "/v1/fittings/fit-1", None, None).await;
    let current: Fitting = parse(&body);
    assert_eq!(current.title, "Republished");
    assert!(current.arrangements.iter().any(|a| a.id == "hand-1"));

    // An older revision is still readable.
    let (status, body) = send(&app, "GET", "/v1/fittings/fit-1?revision=1", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(parse::<Fitting>(&body).revision, 1);

    // Link set replace with a stale expected revision is refused; a fresh one is accepted.
    let set = json!({"id": "evidence", "links": [
        {"id": "E9", "a": {"member": "a", "point": [0, 0, 0]}, "b": {"member": "b", "point": [0, 0, 1]}}]});
    let (status, _) = send(&app, "PUT", "/v1/fittings/fit-1/link-sets/evidence?expectedRevision=1", None, Some(set.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(&app, "PUT", "/v1/fittings/fit-1/link-sets/evidence?expectedRevision=3", None, Some(set)).await;
    assert_eq!(status, StatusCode::OK);

    // Dangling references and mismatched ids are rejected.
    let (status, _) = send(&app, "PUT", "/v1/fittings/fit-1/link-sets/other", None, Some(json!({"id": "other", "links": [
        {"id": "E1", "a": {"member": "zz", "point": [0, 0, 0]}, "b": {"member": "b", "point": [0, 0, 1]}}]}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, "PUT", "/v1/fittings/fit-1/arrangements/x", None, Some(json!({"id": "y", "placements": []}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, "PUT", "/v1/fittings/other-id", None, Some(fitting_doc())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // An arrangement a question points to cannot be deleted; a user's can.
    let (status, _) = send(&app, "DELETE", "/v1/fittings/fit-1/arrangements/q7-b", None, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(&app, "DELETE", "/v1/fittings/fit-1/arrangements/hand-1", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, "DELETE", "/v1/fittings/fit-1/link-sets/evidence", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, "GET", "/v1/fittings/missing", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(&app, "PUT", "/v1/fittings/missing/link-sets/x", None, Some(json!({"links": []}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Everything survives a restart.
    let reopened = FittingStore::open(Some(base.path().join("state/fittings"))).unwrap();
    let fitting = reopened.get("fit-1", None).unwrap();
    assert_eq!(fitting.revision, 6);
    assert!(fitting.link_sets.is_empty());
    assert!(!fitting.arrangements.iter().any(|a| a.id == "hand-1"));
}

#[tokio::test]
async fn read_only_accounts_cannot_publish_fittings() {
    let base = tempfile::tempdir().unwrap();
    let auth = AuthStore::open(&base.path().join("auth.sqlite3"), true, false, 1).unwrap();
    auth.add_user("viewer", "password1", true).unwrap();
    auth.add_user("editor", "password2", false).unwrap();
    let viewer = auth_store_test_headers(&auth.login("viewer", "password1").unwrap());
    let editor = auth_store_test_headers(&auth.login("editor", "password2").unwrap());
    let mut state = content_chunk_test_state(base.path());
    state.fittings = FittingStore::open(None).unwrap();
    state.auth = auth;
    let app = app_router(state, Vec::new(), None);
    assert_eq!(send(&app, "GET", "/v1/fittings", Some(&viewer), None).await.0, StatusCode::OK);
    assert_eq!(send(&app, "PUT", "/v1/fittings/fit-1", Some(&viewer), Some(fitting_doc())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send(&app, "PUT", "/v1/fittings/fit-1", Some(&editor), Some(fitting_doc())).await.0, StatusCode::OK);
    assert_eq!(
        send(&app, "PUT", "/v1/fittings/fit-1/arrangements/hand", Some(&viewer), Some(json!({"author": "user", "placements": []}))).await.0,
        StatusCode::FORBIDDEN
    );
}
