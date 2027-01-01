//! Compatibility with the assembly manager's writer (asm-catalog `status.rs` / `decision.rs`): its files must
//! round-trip through these types without loss, and decision keys must match the keys it assigned.

use newvolim_search_status::api::{
    decision_from_answer, retract_decision, AnswerAction, AnswerRequest, EventQuery,
};
use newvolim_search_status::files::{
    list_decisions, read_events, read_snapshot, submit_decision, CatalogPaths,
};
use newvolim_search_status::{schema, Decision, StatusDoc};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

#[test]
fn asm_catalog_snapshot_round_trips_losslessly() {
    let text = fs::read_to_string(fixtures().join("asm_catalog_latest.json")).unwrap();
    let raw: Value = serde_json::from_str(&text).unwrap();
    let doc: StatusDoc = serde_json::from_str(&text).unwrap();
    doc.check_schema().unwrap();
    assert_eq!(serde_json::to_value(&doc).unwrap(), raw);
}

#[test]
fn asm_catalog_events_parse() {
    let text = fs::read_to_string(fixtures().join("asm_catalog_events.jsonl")).unwrap();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let raw: Value = serde_json::from_str(line).unwrap();
        let e: newvolim_search_status::Event = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_value(&e).unwrap(), raw);
    }
}

#[test]
fn decision_keys_match_asm_catalog() {
    let dir = fixtures().join("asm_catalog_decisions");
    let mut n = 0;
    for e in fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        let d: Decision = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(
            d.key().unwrap(),
            p.file_stem().unwrap().to_string_lossy(),
            "{}",
            p.display()
        );
        n += 1;
    }
    assert_eq!(n, 2);
}

#[test]
fn retract_matches_asm_catalog_retract_shape() {
    let dir = fixtures().join("asm_catalog_decisions");
    let old_key = "e365405cb81b2d3a14d3f979544d7bbd1958de7e3dea9d8753e34686f6fb8883";
    let old: Decision =
        serde_json::from_str(&fs::read_to_string(dir.join(format!("{old_key}.json"))).unwrap())
            .unwrap();
    let golden: Decision = serde_json::from_str(
        &fs::read_to_string(
            dir.join("f172ca2e452b0d56f4595797d68890e83ef704c5e51a87121e907c9f14bd1e14.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let r = retract_decision(&old, old_key, &golden.author, golden.time, &golden.note);
    assert_eq!(r, golden);
}

#[test]
fn schema_file_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("schema/search-status-1.schema.json");
    let generated = serde_json::to_string_pretty(&schema::status_doc()).unwrap() + "\n";
    if std::env::var_os("UPDATE_SEARCH_STATUS_SCHEMA").is_some() {
        fs::write(&path, &generated).unwrap();
    }
    let committed = fs::read_to_string(&path)
        .expect("schema file; regenerate with UPDATE_SEARCH_STATUS_SCHEMA=1");
    assert_eq!(committed, generated, "schema changed; regenerate with UPDATE_SEARCH_STATUS_SCHEMA=1 and bump the version if incompatible");
    let dpath = Path::new(env!("CARGO_MANIFEST_DIR")).join("schema/decision-1.schema.json");
    let dgen = serde_json::to_string_pretty(&schema::decision()).unwrap() + "\n";
    if std::env::var_os("UPDATE_SEARCH_STATUS_SCHEMA").is_some() {
        fs::write(&dpath, &dgen).unwrap();
    }
    assert_eq!(fs::read_to_string(&dpath).unwrap(), dgen);
}

fn temp_catalog() -> (PathBuf, CatalogPaths) {
    let base = std::env::var_os("SEARCH_STATUS_TEST_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let root = base.join(format!(
        "search-status-test-{}-{}",
        std::process::id(),
        rand_suffix()
    ));
    fs::create_dir_all(root.join("status/runs/r1")).unwrap();
    fs::create_dir_all(root.join("decisions/inbox")).unwrap();
    fs::create_dir_all(root.join("decisions/ingested")).unwrap();
    fs::write(
        root.join("catalog.json"),
        r#"{"format":"evidence-catalog/1","specimen":"X"}"#,
    )
    .unwrap();
    fs::copy(
        fixtures().join("asm_catalog_latest.json"),
        root.join("status/latest.json"),
    )
    .unwrap();
    fs::copy(
        fixtures().join("asm_catalog_events.jsonl"),
        root.join("status/events.jsonl"),
    )
    .unwrap();
    let paths = CatalogPaths::resolve(&root).unwrap();
    (root, paths)
}

fn rand_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[test]
fn files_read_and_answer_round_trip() {
    let (root, paths) = temp_catalog();
    assert_eq!(CatalogPaths::resolve(&root.join("status")).unwrap(), paths);
    let (doc, _) = read_snapshot(&paths, None).unwrap();
    assert!(read_snapshot(&paths, Some("../x")).is_err());

    let page = read_events(
        &paths,
        &EventQuery {
            limit: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.events.len(), 2);
    assert_eq!(page.events[0].seq, 5);
    assert_eq!(page.next_before, Some(4));
    let older = read_events(
        &paths,
        &EventQuery {
            before: page.next_before,
            limit: Some(10),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        older.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![3, 2, 1]
    );
    assert_eq!(older.next_before, None);
    let filtered = read_events(
        &paths,
        &EventQuery {
            kind: Some("run_state".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(filtered.events.iter().all(|e| e.kind == "run_state"));

    let q = doc.questions[0].clone();
    let req = AnswerRequest {
        question_id: q.id.clone(),
        action: AnswerAction::Accept,
        subject: None,
        note: "looks right".into(),
        confidence: None,
        strength: None,
    };
    let d = decision_from_answer(&q, &req, "alice", 1_800_000_000.25).unwrap();
    let key = submit_decision(&paths, &d).unwrap();
    assert!(root.join(format!("decisions/inbox/{key}.json")).is_file());
    // the inbox file is exactly a Decision whose key is the file name
    let back: Decision = serde_json::from_str(
        &fs::read_to_string(root.join(format!("decisions/inbox/{key}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(back.key().unwrap(), key);
    assert_eq!(submit_decision(&paths, &d).unwrap(), key, "idempotent");

    let r = retract_decision(&d, &key, "alice", 1_800_000_001.0, "");
    submit_decision(&paths, &r).unwrap();
    let listed = list_decisions(&paths);
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().find(|x| x.key == key).unwrap().withdrawn);

    let bad = AnswerRequest {
        action: AnswerAction::Pick {
            alternative: "nope".into(),
        },
        ..req
    };
    assert!(decision_from_answer(&q, &bad, "alice", 1.0).is_err());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn snapshot_preserves_question_and_alternative_attributes() {
    let (root, paths) = temp_catalog();
    let file = root.join("status/latest.json");
    let mut raw: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let q = &mut raw["questions"][0];
    q["attrs"] = serde_json::json!({"p_best":0.75, "view_spec":{"label":"α"}});
    q["alternatives"] = serde_json::json!([{"id":"a","label":"A","score":0.75,"attrs":{"chosen":true,"view_panel":[1,2]}}]);
    let bytes = serde_json::to_vec(&raw).unwrap();
    #[cfg(feature = "object-store")]
    {
        let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
        pollster::block_on(op.write("status/latest.json", bytes.clone())).unwrap();
        let store =
            newvolim_search_status::object_store::ObjectCatalog::from_operator(op, "mem://test");
        let (doc, _) = store.read_snapshot(None).unwrap();
        assert_eq!(serde_json::to_value(doc).unwrap(), raw);
    }
    fs::write(file, bytes).unwrap();
    let (doc, _) = read_snapshot(&paths, None).unwrap();
    assert_eq!(serde_json::to_value(doc).unwrap(), raw);
    fs::remove_dir_all(root).unwrap();
}
