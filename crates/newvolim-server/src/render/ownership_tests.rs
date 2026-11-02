#[test]
fn render_jobs_and_results_keep_capabilities_grouped() {
    let model = include_str!("model.rs");
    let completion = include_str!("completion.rs");
    let frame_job = model
        .split("pub(crate) struct FrameJob {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("FrameJob fields");
    for field in [
        "admission: FrameAdmission",
        "scene: FrameSceneAuthority",
        "request: FrameRenderRequest",
    ] {
        assert!(frame_job.contains(field), "FrameJob lost {field}");
    }
    for leaked in [
        "sessions:",
        "annotations:",
        "size:",
        "controls:",
        "response:",
    ] {
        assert!(!frame_job.contains(leaked), "FrameJob flattened {leaked}");
    }

    let rendered = model
        .split("pub(crate) struct RenderedFrame {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("RenderedFrame fields");
    for field in [
        "payload: RenderedFramePayload",
        "objects: RenderedObjectCounts",
        "telemetry: RenderedFrameTelemetry",
    ] {
        assert!(rendered.contains(field), "RenderedFrame lost {field}");
    }
    for leaked in ["png:", "objects_shown:", "render_ms:", "cache:"] {
        assert!(
            !rendered.contains(leaked),
            "RenderedFrame flattened {leaked}"
        );
    }
    assert!(model.contains("enum RenderOutput"));
    assert!(model.contains("type RenderResult"));
    assert!(!completion.contains("struct RenderedFrame"));
    assert!(!completion.contains("enum RenderOutput"));
}

#[test]
fn render_policy_and_preparation_stay_under_render_ownership() {
    let bootstrap = include_str!("../bootstrap.rs");
    let routes = include_str!("routes.rs");
    let model = include_str!("model.rs");
    let prepared = include_str!("frame/prepared_scene.rs");
    let dispatcher = include_str!("dispatcher/service.rs");

    assert!(!bootstrap.contains("fn default_slice_axis"));
    assert!(model.contains("const DEFAULT_SLICE_AXIS"));
    assert!(routes.contains("slice_axis: DEFAULT_SLICE_AXIS"));
    assert!(!prepared.contains("render::dispatcher"));
    assert!(!dispatcher.contains("fn session_object_markers"));
}
