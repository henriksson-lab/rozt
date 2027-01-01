//! Writes answers through newvolim-search-status (as the ROZT server does), then lets asm-catalog
//! ingest the inbox and checks that every entry is readable with the same key and content.
use newvolim_search_status::api::{
    decision_from_answer, retract_decision, AnswerAction, AnswerRequest,
};
use newvolim_search_status::files::{submit_decision, CatalogPaths};
use newvolim_search_status::{Alternative, Question, QuestionStatus};
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("usage: interop <empty dir>"));
    let cat = asm_search::Catalog::open(&root, "INTEROP").expect("asm-catalog opens a new catalog");
    let paths = CatalogPaths::resolve(&root).expect("ROZT resolves the catalog");
    let q = Question {
        id: "Q-junction:3|4".into(),
        priority: 0.8,
        status: QuestionStatus::Open,
        title: "t".into(),
        subjects: vec!["junction:3|4".into()],
        kind: "confirm".into(),
        alternatives: vec![Alternative {
            id: "3a|4b".into(),
            label: "3a to 4b".into(),
            score: Some(0.41),
            attrs: Default::default(),
        }],
        tried: vec![],
        view: None,
        attrs: Default::default(),
    };
    let mut written = Vec::new();
    for (i, action) in [
        AnswerAction::Accept,
        AnswerAction::Pick {
            alternative: "3a|4b".into(),
        },
        AnswerAction::Text {
            text: "note \"quoted\" é\n".into(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        let req = AnswerRequest {
            question_id: q.id.clone(),
            action,
            subject: None,
            note: format!("n{i}"),
            confidence: Some(0.7),
            strength: None,
        };
        let d = decision_from_answer(&q, &req, "editor", 1_796_480_000.125 + i as f64).unwrap();
        let key = submit_decision(&paths, &d).unwrap();
        written.push((key, d));
    }
    let r = retract_decision(
        &written[0].1,
        &written[0].0,
        "editor",
        1_796_480_010.5,
        "changed my mind",
    );
    let rkey = submit_decision(&paths, &r).unwrap();
    let ingested = asm_search::decision::ingest_inbox(&cat, "interop")
        .expect("manager ingests ROZT decisions");
    assert_eq!(ingested.len(), 4, "all four inbox files ingested");
    for (key, d) in &written {
        let receipt = cat
            .get(key)
            .unwrap()
            .unwrap_or_else(|| panic!("asm-catalog has no entry {key}"));
        let back = serde_json::to_value(&receipt.result).unwrap();
        assert_eq!(back, serde_json::to_value(d).unwrap(), "content of {key}");
    }
    assert!(cat.get(&rkey).unwrap().is_some());
    let active: Vec<String> = asm_search::decision::active_decisions(&cat)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert!(
        !active.contains(&written[0].0),
        "the retracted answer is no longer active"
    );
    assert!(active.contains(&written[1].0) && active.contains(&written[2].0));
    println!(
        "ok: {} ROZT decisions ingested by asm-catalog with identical keys; retract honoured",
        ingested.len()
    );
}
