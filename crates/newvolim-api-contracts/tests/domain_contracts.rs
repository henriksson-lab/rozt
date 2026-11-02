use newvolim_api_contracts::{domains, render_path, HttpMethod, RouteContract};

fn assert_json_contract<R: newvolim_api_contracts::TypedJsonRouteContract>() {}

#[test]
fn domain_facades_preserve_marker_types_and_paths() {
    assert_json_contract::<domains::jobs::SubmitJob>();
    assert_json_contract::<domains::tracking::TrackingLineage>();
    fn assert_route<R: RouteContract>() {}
    assert_route::<domains::sam::SamPreview>();

    assert_eq!(
        <domains::jobs::SubmitJob as RouteContract>::METHOD,
        HttpMethod::Post
    );
    assert_eq!(
        <domains::jobs::SubmitJob as RouteContract>::PATH,
        "/v1/jobs"
    );
    assert_eq!(
        <domains::render::PortableChunks as RouteContract>::PATH,
        "/v1/datasets/{dataset}/portable/chunks"
    );
}

#[test]
fn domain_path_and_serde_fixtures_are_wire_stable() {
    let path = domains::tracking::DatasetTrackPath {
        dataset: "cells / one".into(),
        objects: "nuclei".into(),
        track: 41,
    };
    assert_eq!(
        render_path::<domains::tracking::TrackingLineage>(&path).unwrap(),
        "/v1/datasets/cells%20%2F%20one/tracking/nuclei/lineage/41"
    );
    assert_eq!(
        serde_json::to_value(&path).unwrap(),
        serde_json::json!({
            "dataset": "cells / one",
            "objects": "nuclei",
            "track": 41
        })
    );

    let upload = domains::jobs::UploadOffsetQuery {
        offset: 9_007_199_254_740_993,
    };
    assert_eq!(
        serde_json::to_string(&upload).unwrap(),
        r#"{"offset":9007199254740993}"#
    );
}

#[test]
fn registry_is_cross_domain_but_domain_facades_are_explicit() {
    let inventory = domains::registry::inventory().collect::<Vec<_>>();
    for expected in [
        <domains::catalog::ListDatasets as RouteContract>::PATH,
        <domains::jobs::SubmitJob as RouteContract>::PATH,
        <domains::render::PortableChunks as RouteContract>::PATH,
        <domains::tracking::TrackingLineage as RouteContract>::PATH,
    ] {
        assert!(inventory.iter().any(|route| route.path == expected));
    }

    let source = include_str!("../src/endpoint/domains.rs");
    assert!(
        !source.contains("::*"),
        "domain facades must use explicit exports"
    );
    assert_eq!(source.matches("pub mod registry").count(), 1);
}

#[test]
fn legacy_constant_and_handler_path_compatibility_remain_identical() {
    assert_eq!(
        domains::jobs::SUBMIT_JOB.path,
        <domains::jobs::SubmitJob as RouteContract>::PATH
    );
    assert_eq!(
        domains::render::FRAME_SOCKET.path,
        <domains::render::FrameSocket as RouteContract>::PATH
    );
    assert_eq!(
        domains::tracking::TRACKING_LINEAGE.path,
        <domains::tracking::TrackingLineage as RouteContract>::PATH
    );

    // Compatibility extractors are deliberately retained until server handlers accept the named
    // path DTO directly. Their inventory policy is the auditable removal condition.
    let compatibility = domains::registry::inventory()
        .filter(|route| route.compatibility.is_some())
        .count();
    assert!(compatibility > 0);
}
