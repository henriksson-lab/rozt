use crate::rust_semantic::RustFacts;

#[test]
fn render_jobs_and_results_keep_capabilities_grouped() {
    let dispatcher_model = include_str!("dispatcher/model.rs");
    let frame_model = include_str!("frame/model.rs");
    let encoding = include_str!("encoding.rs");
    let completion = include_str!("completion.rs");
    let frame_job = dispatcher_model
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

    let rendered = encoding
        .split("pub(crate) struct RenderedFrame {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("RenderedFrame fields");
    for field in [
        "payload: RenderedFramePayload",
        "objects: RenderedObjectCounts",
        "telemetry: RenderedFrameTelemetry",
        "backend: RenderBackendIdentity",
        "convergence: FrameConvergence",
    ] {
        assert!(rendered.contains(field), "RenderedFrame lost {field}");
    }
    for leaked in ["png:", "objects_shown:", "render_ms:", "cache:"] {
        assert!(
            !rendered.contains(leaked),
            "RenderedFrame flattened {leaked}"
        );
    }
    assert!(frame_model.contains("enum RenderOutput"));
    assert!(frame_model.contains("type RenderResult"));
    assert!(!completion.contains("struct RenderedFrame"));
    assert!(!completion.contains("enum RenderOutput"));
}

#[test]
fn renderer_labels_never_drive_backend_or_convergence_control_flow() {
    let routes = RustFacts::parse(include_str!("routes.rs"));
    let dispatcher = RustFacts::parse(include_str!("dispatcher/service.rs"));
    let socket = RustFacts::parse(include_str!("socket_state.rs"));
    for facts in [&routes, &dispatcher, &socket] {
        assert!(!facts.has_method_call_on_field("renderer", "starts_with"));
        assert!(!facts.has_string_comparison_on_field("renderer"));
        assert!(!facts.has_string_comparison_on_field("progress"));
    }
    let encoding = RustFacts::parse(include_str!("encoding.rs"));
    assert!(encoding.struct_field_type_contains(
        "RenderedFrame",
        "backend",
        "RenderBackendIdentity"
    ));
    assert!(encoding.struct_field_type_contains(
        "RenderedFrame",
        "convergence",
        "FrameConvergence"
    ));
}

#[test]
fn render_policy_and_preparation_stay_under_render_ownership() {
    let bootstrap = include_str!("../bootstrap.rs");
    let routes = include_str!("routes.rs");
    let socket = include_str!("socket_state.rs");
    let prepared = include_str!("frame/prepared_scene.rs");
    let dispatcher = include_str!("dispatcher/service.rs");

    assert!(!bootstrap.contains("fn default_slice_axis"));
    assert!(socket.contains("const DEFAULT_SLICE_AXIS"));
    assert!(socket.contains("slice_axis: DEFAULT_SLICE_AXIS"));
    assert!(!prepared.contains("render::dispatcher"));
    assert!(!dispatcher.contains("fn session_object_markers"));
}
