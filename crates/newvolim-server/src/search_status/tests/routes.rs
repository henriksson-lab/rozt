//! Endpoint tests for search status sources against a fixture catalog (included from `tests.rs`).

use super::*;
use crate::search_status::{store::SearchStatusError, SearchStatusStore};
use axum::{body::Body, http::Request};
use newvolim_search_status::{
    api::{DecisionReceipt, EventPage, QuestionQueue, SnapshotResponse, SourceList},
    Decision,
};
use serde_json::{json, Value};
use std::{fs, path::Path};
use tower::ServiceExt;

/// A generic fixture catalog: two runs, 250 events, three questions (alternatives, tried, view).
fn write_fixture_catalog(root: &Path) {
    fs::create_dir_all(root.join("status/runs/run-1")).unwrap();
    fs::create_dir_all(root.join("status/runs/run-2")).unwrap();
    fs::create_dir_all(root.join("decisions/inbox")).unwrap();
    fs::create_dir_all(root.join("decisions/ingested")).unwrap();
    fs::write(
        root.join("catalog.json"),
        r#"{"format":"evidence-catalog/1","specimen":"S1"}"#,
    )
    .unwrap();
    let doc = |run: &str, state: &str| {
        json!({
            "schema": "search-status/1",
            "header": {"title": "Fixture search", "subject": "S1", "run_id": run, "state": state,
                "stop_reason": "2 open questions need a decision", "started": 1000.0, "updated": 1010.0,
                "history": [
                    {"run_id": "run-1", "started": 900.0, "ended": 950.0, "state": "parked", "stop_reason": "x"},
                    {"run_id": "run-2", "started": 1000.0, "ended": null, "state": state, "stop_reason": ""}
                ]},
            "resources": {"workers_live": 2, "workers_requested": 4, "workers_queued": 2,
                "tasks": {"pending": 5, "leased": 2, "done": 40, "failed": 1, "reissued": 1, "cached": 60},
                "compute_s": 321.5, "budget_s": 3600.0, "cache_hit_rate": 0.59},
            "metrics": [{"id": "open_questions", "label": "Open questions", "unit": "",
                "points": [[1000.0, 5.0], [1005.0, 3.0], [1010.0, 2.0]]}],
            "graph": {
                "nodes": [
                    {"id": "a", "label": "A", "group": "g1", "state": "settled_by_evidence", "confidence": 0.9, "attrs": {}},
                    {"id": "b", "label": "B", "group": "g1", "state": "alternatives_open", "confidence": null, "attrs": {}},
                    {"id": "c", "label": "C", "group": "g2", "state": "no_evidence", "confidence": null, "attrs": {"size": 3}}
                ],
                "edges": [
                    {"id": "a|b", "a": "a", "b": "b", "kind": "contact", "state": "settled_by_user", "confidence": 1.0, "label": "", "attrs": {}},
                    {"id": "b|c", "a": "b", "b": "c", "kind": "link", "state": "conflicting", "confidence": 0.2, "label": "", "attrs": {}}
                ]},
            "questions": [
                {"id": "Q1", "priority": 0.4, "status": "open", "title": "Which way does b go?", "subjects": ["link:b|c"],
                 "kind": "choose", "alternatives": [{"id": "up", "label": "Up", "score": 0.6}, {"id": "down", "label": "Down", "score": 0.3}],
                 "tried": ["more evidence at low resolution"], "view": "?sharedView=sv_fixture"},
                {"id": "Q2", "priority": 0.9, "status": "open", "title": "Is a|b right?", "subjects": ["link:a|b"],
                 "kind": "confirm", "alternatives": [], "tried": [], "view": null},
                {"id": "Q3", "priority": 0.1, "status": "self_resolved", "title": "Old", "subjects": [], "kind": "",
                 "alternatives": [], "tried": [], "view": null}
            ],
            "best": {"label": "best so far", "key": null, "view": null, "score": 0.5},
            "recent_events": []
        })
    };
    fs::write(
        root.join("status/latest.json"),
        serde_json::to_vec(&doc("run-2", "running")).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("status/runs/run-2/snapshot.json"),
        serde_json::to_vec(&doc("run-2", "running")).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("status/runs/run-1/snapshot.json"),
        serde_json::to_vec(&doc("run-1", "parked")).unwrap(),
    )
    .unwrap();
    let mut events = String::new();
    for seq in 1..=250u64 {
        let (kind, level) = match seq % 5 {
            0 => ("settled", "info"),
            1 => ("task_failed", "error"),
            _ => ("task_done", "info"),
        };
        let run = if seq <= 100 { "run-1" } else { "run-2" };
        events.push_str(&serde_json::to_string(&json!({"seq": seq, "t": 900.0 + seq as f64, "run_id": run, "level": level,
            "kind": kind, "subject": format!("item{seq}"), "message": format!("event number {seq}"), "data": null})).unwrap());
        events.push('\n');
    }
    events.push_str("not json\n");
    fs::write(root.join("status/events.jsonl"), events).unwrap();
}

pub(super) fn search_state(base: &Path) -> (AppState, std::path::PathBuf) {
    let catalog = base.join("catalogs/s1");
    write_fixture_catalog(&catalog);
    let mut state = content_chunk_test_state(base);
    state.search_status = SearchStatusStore::open(
        Some(&base.join("state")),
        newvolim_io::LocalSourcePolicy::new([base.join("catalogs")]).unwrap(),
        vec![("demo".into(), catalog.join("status"))],
    )
    .unwrap();
    (state, catalog)
}

pub(super) async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: Option<&HeaderMap>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(headers) = headers {
        for (name, value) in headers {
            request = request.header(name, value);
        }
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 24)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

#[tokio::test]
async fn search_status_routes_read_snapshot_events_and_questions() {
    let base = tempfile::tempdir().unwrap();
    let (state, _) = search_state(base.path());
    let app = app_router(state, Vec::new(), None);

    let (status, body) = send(&app, "GET", "/v1/search-status", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let list: SourceList = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.sources.len(), 1);
    let source = &list.sources[0];
    assert!(source.has_status && source.can_answer);
    assert_eq!(source.open_questions, 2);
    assert_eq!(
        source.state,
        Some(newvolim_search_status::RunState::Running)
    );

    let (status, body) = send(&app, "GET", "/v1/search-status/demo/snapshot", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let snap: SnapshotResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(snap.doc.header.run_id, "run-2");
    assert_eq!(snap.doc.graph.edges.len(), 2);
    let (_, body) = send(
        &app,
        "GET",
        "/v1/search-status/demo/snapshot?run=run-1",
        None,
        None,
    )
    .await;
    let snap: SnapshotResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(snap.doc.header.run_id, "run-1");
    let (status, _) = send(
        &app,
        "GET",
        "/v1/search-status/demo/snapshot?run=..%2Fx",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, "GET", "/v1/search-status/nope/snapshot", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // paged, newest first
    let (status, body) = send(
        &app,
        "GET",
        "/v1/search-status/demo/events?limit=100",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: EventPage = serde_json::from_slice(&body).unwrap();
    assert_eq!(page.events.len(), 100);
    assert_eq!(page.events[0].seq, 250);
    assert_eq!(page.next_before, Some(151));
    assert_eq!(page.newest_seq, Some(250));
    assert_eq!(page.skipped_lines, 1);
    assert_eq!(page.kinds.iter().map(|k| k.count).sum::<u64>(), 250);
    let (_, body) = send(
        &app,
        "GET",
        "/v1/search-status/demo/events?limit=100&before=151",
        None,
        None,
    )
    .await;
    let page2: EventPage = serde_json::from_slice(&body).unwrap();
    assert_eq!(page2.events[0].seq, 150);
    // filters
    let (_, body) = send(
        &app,
        "GET",
        "/v1/search-status/demo/events?kind=task_failed&run=run-1",
        None,
        None,
    )
    .await;
    let failed: EventPage = serde_json::from_slice(&body).unwrap();
    assert_eq!(failed.matching, 20);
    assert!(failed
        .events
        .iter()
        .all(|e| e.kind == "task_failed" && e.run_id == "run-1"));
    let (_, body) = send(
        &app,
        "GET",
        "/v1/search-status/demo/events?text=NUMBER%20249",
        None,
        None,
    )
    .await;
    let found: EventPage = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        found.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![249]
    );
    // tail
    let (_, body) = send(
        &app,
        "GET",
        "/v1/search-status/demo/events?after=248",
        None,
        None,
    )
    .await;
    let tail: EventPage = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        tail.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![250, 249]
    );
    let (status, _) = send(
        &app,
        "GET",
        "/v1/search-status/demo/events?bogus=1",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = send(&app, "GET", "/v1/search-status/demo/questions", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let queue: QuestionQueue = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        queue
            .questions
            .iter()
            .map(|q| q.id.as_str())
            .collect::<Vec<_>>(),
        vec!["Q2", "Q1", "Q3"]
    );
    assert!(queue.submitted.is_empty());
}

#[tokio::test]
async fn search_status_answers_become_decision_entries_and_can_be_withdrawn() {
    let base = tempfile::tempdir().unwrap();
    let (state, catalog) = search_state(base.path());
    let app = app_router(state, Vec::new(), None);

    let (status, body) = send(&app, "POST", "/v1/search-status/demo/answers", None,
        Some(json!({"question_id": "Q1", "action": {"type": "pick", "alternative": "down"}, "note": "seen in the view"}))).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let receipt: DecisionReceipt = serde_json::from_slice(&body).unwrap();
    // auth off: the principal is "anonymous"
    assert_eq!(receipt.decision.author, "anonymous");
    assert_eq!(receipt.decision.subject, "link:b|c");
    assert_eq!(receipt.decision.kind, "pick");
    assert_eq!(receipt.decision.value, json!("down"));
    assert_eq!(receipt.decision.answers.as_deref(), Some("Q1"));
    let file = catalog.join("decisions/inbox").join(&receipt.inbox_file);
    let written: Decision = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(written, receipt.decision);
    assert_eq!(written.key().unwrap(), receipt.key);
    assert_eq!(receipt.inbox_file, format!("{}.json", receipt.key));

    for (body, expected) in [
        (
            json!({"question_id": "Q1", "action": {"type": "pick", "alternative": "sideways"}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"question_id": "Q9", "action": {"type": "accept"}}),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({"question_id": "Q2", "action": {"type": "text", "text": "  "}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"question_id": "Q2", "action": {"type": "accept"}, "confidence": 1.5}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, _) = send(
            &app,
            "POST",
            "/v1/search-status/demo/answers",
            None,
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, expected, "{body}");
    }
    let (status, body) = send(
        &app,
        "POST",
        "/v1/search-status/demo/answers",
        None,
        Some(json!({"question_id": "Q2", "action": {"type": "text", "text": "check the far end"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let comment: DecisionReceipt = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        comment.decision.strength,
        newvolim_search_status::Strength::Soft
    );

    // simulate the manager ingesting the first answer
    fs::rename(
        &file,
        catalog.join("decisions/ingested").join(&receipt.inbox_file),
    )
    .unwrap();
    let (status, body) = send(
        &app,
        "POST",
        "/v1/search-status/demo/withdrawals",
        None,
        Some(json!({"key": receipt.key, "note": "wrong"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let retract: DecisionReceipt = serde_json::from_slice(&body).unwrap();
    assert_eq!(retract.decision.kind, "retract");
    assert_eq!(
        retract.decision.supersedes.as_deref(),
        Some(receipt.key.as_str())
    );

    let (_, body) = send(&app, "GET", "/v1/search-status/demo/questions", None, None).await;
    let queue: QuestionQueue = serde_json::from_slice(&body).unwrap();
    assert_eq!(queue.submitted.len(), 3);
    let first = queue
        .submitted
        .iter()
        .find(|d| d.key == receipt.key)
        .unwrap();
    assert!(first.ingested && first.withdrawn);
}

#[tokio::test]
async fn search_status_sources_register_only_below_the_allowed_roots_and_persist() {
    let base = tempfile::tempdir().unwrap();
    let (state, catalog) = search_state(base.path());
    let app = app_router(state, Vec::new(), None);
    let outside = base.path().join("elsewhere");
    write_fixture_catalog(&outside);

    let (status, body) = send(&app, "POST", "/v1/search-status", None,
        Some(json!({"id": "second", "label": "Second search", "path": catalog.display().to_string()}))).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let (status, _) = send(
        &app,
        "POST",
        "/v1/search-status",
        None,
        Some(json!({"id": "third", "path": outside.display().to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(
        &app,
        "POST",
        "/v1/search-status",
        None,
        Some(json!({"id": "demo", "path": catalog.display().to_string()})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "command-line sources cannot be replaced"
    );
    let (status, _) = send(
        &app,
        "POST",
        "/v1/search-status",
        None,
        Some(json!({"id": "bad/id", "path": catalog.display().to_string()})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // persisted registrations survive a restart; command-line ones come from the command line
    let reopened = SearchStatusStore::open(
        Some(&base.path().join("state")),
        newvolim_io::LocalSourcePolicy::new([base.path().join("catalogs")]).unwrap(),
        Vec::new(),
    )
    .unwrap();
    let ids: Vec<String> = reopened
        .list()
        .unwrap()
        .sources
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(ids, vec!["second".to_owned()]);
    assert_eq!(
        reopened.catalog_root("second").unwrap(),
        fs::canonicalize(&catalog).unwrap()
    );
    assert!(matches!(
        reopened.catalog_root("demo"),
        Err(SearchStatusError::NotFound(_))
    ));
}

#[test]
fn search_status_command_line_sources_parse_and_reject_duplicates() {
    use crate::search_status::store::parse_source_args;
    assert_eq!(
        parse_source_args(&["a=/x".into()]).unwrap(),
        vec![("a".to_owned(), std::path::PathBuf::from("/x"))]
    );
    assert!(parse_source_args(&["a=/x".into(), "a=/y".into()]).is_err());
    assert!(parse_source_args(&["noequals".into()]).is_err());
    assert!(parse_source_args(&["../a=/x".into()]).is_err());
}
