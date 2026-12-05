use newvolim_fitting::{Fitting, SCHEMA};
use serde_json::json;

fn example() -> serde_json::Value {
    json!({
        "schema": "rozt.fitting/1",
        "id": "demo-fit",
        "title": "Two pieces",
        "members": [
            {"id": "a", "datasetId": "piece-a", "instanceId": "primary", "group": "row1"},
            {"id": "b", "datasetId": "piece-b", "label": "Piece B", "group": "row1", "order": 2}
        ],
        "arrangements": [
            {"id": "best", "label": "Best", "kind": "best",
             "placements": [{"member": "b", "placement": {"rotationXyzw": [0, 0, 0, 1], "translationXyz": [10, 0, 0]}}]},
            {"id": "alt", "label": "Alternative", "placements": [
                {"member": "b", "placement": {"translationXyz": [0, 10, 0]}, "visible": true}]}
        ],
        "linkSets": [
            {"id": "evidence", "label": "Evidence", "scoreLabel": "p",
             "categories": [{"id": "candidate", "dashed": true, "color": [128, 128, 128]}],
             "links": [
                {"id": "E1", "a": {"member": "a", "point": [1, 2, 3]}, "b": {"member": "b", "point": [4, 5, 6]},
                 "score": 0.62, "category": "confident", "metadata": {"source": "test"}},
                {"id": "E2", "a": {"member": "a", "point": [0, 0, 0]}, "b": {"member": "b", "point": [0, 0, 1]},
                 "category": "candidate"}
             ]}
        ],
        "search": {"source": "asm-1"},
        "questions": [{"question": "Q7", "alternatives": [
            {"alternative": "A", "arrangement": "best"}, {"alternative": "B", "arrangement": "alt"}]}],
        "metadata": {"run": "r1"}
    })
}

#[test]
fn example_round_trips_and_validates() {
    let fitting: Fitting = serde_json::from_value(example()).unwrap();
    fitting.validate().unwrap();
    assert_eq!(fitting.schema, SCHEMA);
    let again: Fitting = serde_json::from_value(serde_json::to_value(&fitting).unwrap()).unwrap();
    assert_eq!(fitting, again);
    let summary = fitting.summary();
    assert_eq!(summary.datasets, vec!["piece-a".to_owned(), "piece-b".to_owned()]);
    assert_eq!(summary.link_sets[0].links, 2);
}

fn rejects(edit: impl FnOnce(&mut serde_json::Value), needle: &str) {
    let mut value = example();
    edit(&mut value);
    let error = serde_json::from_value::<Fitting>(value).map_err(|e| e.to_string()).and_then(|f| f.validate()).unwrap_err();
    assert!(error.contains(needle), "{error:?} should mention {needle:?}");
}

#[test]
fn dangling_references_are_rejected() {
    rejects(|v| v["linkSets"][0]["links"][0]["b"]["member"] = json!("zz"), "unknown member");
    rejects(|v| v["arrangements"][0]["placements"][0]["member"] = json!("zz"), "unknown member");
    rejects(|v| v["questions"][0]["alternatives"][0]["arrangement"] = json!("nope"), "unknown arrangement");
}

#[test]
fn invalid_values_are_rejected() {
    rejects(|v| v["schema"] = json!("rozt.fitting/2"), "unsupported fitting schema");
    rejects(|v| v["id"] = json!("../x"), "invalid fitting id");
    rejects(|v| v["linkSets"][0]["links"][1]["id"] = json!("E1"), "duplicate link id");
    rejects(|v| v["members"][1]["id"] = json!("a"), "duplicate member");
    rejects(|v| v["arrangements"][0]["placements"][0]["placement"]["rotationXyzw"] = json!([0, 0, 0, 2]), "unit quaternion");
    rejects(|v| v["linkSets"][0]["scoreRange"] = json!([1, 0]), "scoreRange");
}

#[test]
fn schema_is_generated() {
    let schema = newvolim_fitting::schema::fitting();
    assert!(schema.to_string().contains("linkSets"));
}

#[test]
fn schema_file_is_current() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schema/fitting-1.schema.json");
    let generated = serde_json::to_string_pretty(&newvolim_fitting::schema::fitting()).unwrap() + "\n";
    if std::env::var_os("UPDATE_FITTING_SCHEMA").is_some() {
        std::fs::write(&path, &generated).unwrap();
    }
    let committed = std::fs::read_to_string(&path).expect("schema file; regenerate with UPDATE_FITTING_SCHEMA=1");
    assert_eq!(committed, generated, "schema changed; regenerate with UPDATE_FITTING_SCHEMA=1");
}
