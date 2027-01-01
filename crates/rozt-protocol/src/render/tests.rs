use crate::{
    FrameRequest, GateClause, GateDefinition, GatePlotKind, GatePlotRequest, RenderClientId,
    RenderStreamId, RenderView, ScenePlanParameters, ScenePlanRequest, SegmentSeedRef,
    SegmentSplitRequest, TrackGate, TrackStat, TrackingLineageQuery, TrackingOverviewQuery,
    TrackingTrailsQuery, VolumeRenderIntent,
};

#[test]
fn frame_gate_and_segment_contracts_are_strict_and_round_trip() {
    let frame = FrameRequest {
        render_client: RenderClientId::new(std::num::NonZeroU64::MIN),
        dataset: "cells / one".into(),
        render_stream: RenderStreamId::VOLUME,
        width: 320,
        height: 200,
        orbit_x: 4,
        orbit_y: -2,
        zoom: 1.5,
        focus_xyz: None,
        orientation: Some([0.0, 0.0, 0.0, 1.0]),
        request_id: 9,
        view_generation: 3,
        scene_revision: 7,
        view: RenderView::Volume,
        render_intent: VolumeRenderIntent::Interactive,
        depth: false,
        lossy_interactive: true,
        interactive_quality: 65,
        x: None,
        y: None,
        z: None,
        slice_axis: 2,
        slice_zooms: None,
        object_overlays: Vec::new(),
        selected_label_overlays: Vec::new(),
        movie_scene: None,
        instance_overlays: Vec::new(),
    };
    let value = serde_json::to_value(&frame).unwrap();
    assert_eq!(value["viewGeneration"], 3);
    assert_eq!(value["lossyInteractive"], true);
    assert_eq!(value["interactiveQuality"], 65);
    assert_eq!(
        serde_json::from_value::<FrameRequest>(value).unwrap(),
        frame
    );

    let gate = GatePlotRequest {
        kind: GatePlotKind::Scatter,
        x: "area".into(),
        y: Some("mean".into()),
        color: None,
        x_range: None,
        bins: 64,
        gate: GateDefinition {
            all: vec![GateClause::Track {
                track: TrackGate {
                    column: "area".into(),
                    stat: TrackStat::Delta,
                    min: -2.0,
                    max: 5.0,
                },
            }],
        },
    };
    let value = serde_json::to_value(&gate).unwrap();
    assert_eq!(value["gate"]["all"][0]["track"]["stat"], "delta");
    assert_eq!(
        serde_json::from_value::<GatePlotRequest>(value).unwrap(),
        gate
    );
    assert!(
        serde_json::from_value::<GatePlotRequest>(serde_json::json!({
            "kind":"histogram", "x":"area", "bins":64, "gate":{"all":[]},
            "toggledOnly":true
        }))
        .is_err()
    );

    let split = SegmentSplitRequest {
        expected_revision: 4,
        segment: Some(8),
        seeds_a: vec![SegmentSeedRef::Fragment(10)],
        seeds_b: vec![SegmentSeedRef::Voxel([2, 3, 4])],
        t: 1,
    };
    assert_eq!(
        serde_json::from_value::<SegmentSplitRequest>(serde_json::to_value(&split).unwrap())
            .unwrap(),
        split
    );
}

#[test]
fn tracking_queries_are_one_strict_contract_for_browser_and_server() {
    let query = TrackingTrailsQuery {
        t: 9,
        back: 5,
        forward: 2,
        x0: 1.0,
        x1: 2.0,
        y0: 3.0,
        y1: 4.0,
        z0: None,
        z1: Some(8.0),
        drift: true,
        max: 400,
        tracks: Some("11,12".into()),
        any_time: true,
    };
    let encoded = serde_urlencoded::to_string(&query).unwrap();
    assert_eq!(
        serde_urlencoded::from_str::<TrackingTrailsQuery>(&encoded).unwrap(),
        query
    );
    assert!(serde_urlencoded::from_str::<TrackingLineageQuery>("up=2&unknown=3").is_err());

    let defaults = serde_urlencoded::from_str::<TrackingOverviewQuery>("").unwrap();
    assert_eq!(defaults, TrackingOverviewQuery::default());
}

#[test]
fn scene_plan_body_has_stable_content_identity_and_detects_mutation() {
    let parameters = ScenePlanParameters {
        authorities: Vec::new(),
        recipe: None,
        width: 640,
        height: 480,
        timepoint: Some(3),
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.25,
        orientation: Some([0.0, 0.0, 0.0, 1.0]),
        focus_xyz: Some([0.25, 0.5, 0.75]),
        levels: Some(vec![2, 1]),
        excluded_channels: Some(vec![(7, 2)]),
        isosurfaces: None,
    };
    let request = ScenePlanRequest::new(parameters.clone()).unwrap();
    assert!(request.request_hash.starts_with("sha256:"));
    assert_eq!(
        ScenePlanRequest::new(parameters).unwrap().request_hash,
        request.request_hash
    );
    request.validate_hash().unwrap();

    let mut changed = request;
    changed.parameters.width += 1;
    assert!(changed.validate_hash().is_err());
}
