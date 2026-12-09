//! Shared raw-plane canvas adapter.

use crate::app::application::session::Session;
use crate::app::core::plane_support::label_supports_plane;
use crate::app::services::raw_plane_pipeline::{RawLabelLayer, RawPlaneContent, RawPlaneState};
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_scene::authoring::Annotation;
use std::rc::Rc;

use super::input_policy::implicitly_inspects_lineage;
use super::raw_plane_annotations::{
    annotation_z_fade, closest_annotation_edge, is_rectangle_annotation, move_annotation_drag,
    selected_handle,
};

thread_local! {
    /// The block cache last handed to a raw plane, reported by the renderer diagnostics.
    static BLOCK_CACHE: std::cell::RefCell<Option<newvolim_residency::ChunkCache>> =
        const { std::cell::RefCell::new(None) };
}

/// `window.__roztRendererDiagnostics()` for browser tests; installed once when debug tools are on.
pub(super) fn install_diagnostics_hook() {
    use wasm_bindgen::JsCast;
    thread_local! {
        static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if INSTALLED.with(|installed| installed.replace(true)) {
        return;
    }
    let hook = wasm_bindgen::closure::Closure::<dyn Fn() -> wasm_bindgen::JsValue>::new(|| {
        match renderer_diagnostics_json() {
            Ok(text) => wasm_bindgen::JsValue::from_str(&text),
            Err(message) => wasm_bindgen::JsValue::from_str(&format!("{{\"error\":{message:?}}}")),
        }
    });
    let _ = js_sys::Reflect::set(
        &web_sys::window().expect("browser window").into(),
        &"__roztRendererDiagnostics".into(),
        hook.as_ref().unchecked_ref(),
    );
    hook.forget();
}

pub(super) fn renderer_diagnostics_json() -> Result<String, String> {
    let renderer = super::plane_gl_renderer::diagnostics_json()?;
    let mut diagnostics = serde_json::from_str::<serde_json::Value>(&renderer)
        .map_err(|error| format!("renderer diagnostics were invalid JSON: {error}"))?;
    let transport = serde_json::to_value(
        crate::app::services::raw_plane_pipeline::raw_plane_transport_diagnostics(),
    )
    .map_err(|error| format!("transport diagnostics could not be serialized: {error}"))?;
    diagnostics["transport"] = transport;
    diagnostics["cpuCache"] =
        serde_json::to_value(crate::plane_loading::shared_plane_cache_metrics())
            .map_err(|error| format!("plane cache diagnostics could not be serialized: {error}"))?;
    // The shared raw source-block cache (browser 3D bricks, rotated-layer reslices, warp boxes).
    if let Some(blocks) = BLOCK_CACHE.with(|cache| cache.borrow().clone()) {
        let telemetry = blocks.telemetry();
        diagnostics["blockCache"] = serde_json::json!({
            "hits": telemetry.hits,
            "misses": telemetry.misses,
            "evictions": telemetry.evictions,
            "entries": telemetry.entries,
            "bytes": telemetry.bytes,
            "pinnedBytes": telemetry.pinned_bytes,
            "inFlight": telemetry.in_flight,
            "budgetBytes": crate::app::services::render_store::chunk_cache_words() * 4,
        });
    }
    serde_json::to_string(&diagnostics)
        .map_err(|error| format!("combined diagnostics could not be serialized: {error}"))
}

#[derive(Clone)]
pub(in crate::app) enum AnnotationHandle {
    Body,
    Vertex(usize, usize),
    Corner([f64; 2]),
}

#[derive(Clone)]
pub(in crate::app) struct AnnotationDrag {
    pub(in crate::app) original: Annotation,
    pub(in crate::app) start: [f64; 2],
    pub(in crate::app) handle: AnnotationHandle,
}

use super::raw_plane_surface::RawPlaneSurface;

#[component]
pub(in crate::app) fn RawPlaneCanvas(
    plane: Plane,
    cut: Signal<u32>,
    pane_id: PaneId,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let deformation_editor =
        use_context::<crate::app::features::deformation::DeformationEditor>();
    let (h_axis, v_axis, cut_axis) = plane.axes();
    // Workspace focus and zoom are deliberately stored as joined values so one atomic command can
    // update linked views. A raw reactive read of those containers, however, woke every expensive
    // pane-source builder for an XY-only zoom. This equality-filtered projection is the boundary:
    // downstream work runs only when this pane's two visible axes or its own zoom changed.
    let camera = Memo::new(move |_| {
        let focus = session.resources.workspace().pane_camera(plane);
        let zoom = *session.resources.workspace().zoom_2d.get().get(plane);
        ([focus[h_axis], focus[v_axis]], zoom)
    });
    let content = RwSignal::<Option<Rc<RawPlaneContent>>, LocalStorage>::new_local(None);
    Effect::new(move |_| {
        let Some(dataset) = session.identity.dataset().get() else {
            content.set(None);
            return;
        };
        let Some(shape_xyz) = session.resources.workspace().voxel_shape.get() else {
            content.set(None);
            return;
        };
        if let Some(editor) = deformation_editor {
            // Presentation-only |D| tint; tracked here so a change restyles warped tiles.
            crate::app::services::raw_plane_pipeline::set_magnitude_tint(editor.tint_um());
        }
        let current_label_layers = session.resources.features().label_layers().get();
        let current_hovered_labels = session.resources.features().hovered_labels().get();
        let _ = session.shell.layout_revision().get();
        let batch_generation = session.resources.runtime().tile_generation().get();
        let Some(workspace_identity) = session.resources.workspace().identity.get() else {
            content.set(None);
            return;
        };
        let owner = session.resources.current_tab();
        let (cache, label_cache, source_plan_cache) = session
            .resources
            .dataset_caches_or_create(owner.id.authority.clone());
        let blocks = session.resources.render().chunk_cache();
        BLOCK_CACHE.with(|cache| *cache.borrow_mut() = blocks.clone());
        let cache = cache.with_full_blocks(blocks);
        let render_stream =
            newvolim_protocol::RenderStreamId::workspace_pane(workspace_identity.token, pane_id.0);
        let Some(render_client) = owner.render_client else {
            content.set(None);
            return;
        };
        content.set(Some(Rc::new(RawPlaneContent {
            tab_id: owner.id.clone(),
            origin: session.identity.origin().get(),
            dataset,
            canonical_dataset_id: owner.id.authority.dataset_id.clone(),
            publication: workspace_identity.publication,
            source_revision: session.resources.workspace().source_revision.get(),
            render_client,
            label_content_revision: session
                .resources
                .features()
                .label_content_revision()
                .get()
                .value(),
            label_presentation_revision: session
                .resources
                .features()
                .label_presentation_revision()
                .get()
                .0,
            shape_xyz,
            pyramid_shapes_xyz: session.resources.workspace().pyramid_shapes_xyz.get(),
            spacing_xyz: session.resources.workspace().voxel_spacing.get(),
            layers: session.resources.workspace().layers.get(),
            windows: session.resources.workspace().slice_windows.get(),
            timepoint: session.resources.workspace().timepoint.get(),
            batch_generation,
            interaction_active: session.resources.workspace().plane_interaction_active.get(),
            render_stream,
            owner_token: session
                .resources
                .active_tab()
                .map(|owner| owner.request_token),
            cache,
            labels: current_label_layers
                .into_iter()
                .filter(|layer| {
                    layer.visible && label_supports_plane(layer.summary.shape_xyz, plane)
                })
                .map(|layer| RawLabelLayer {
                    identity_generation: Session::identity_generation(&layer).cloned(),
                    selected: layer.selections().map(|value| value.id).collect(),
                    hovered: current_hovered_labels
                        .iter()
                        .filter(|(name, _)| name == &layer.summary.name && layer.hover_outline)
                        .map(|(_, value)| value.id)
                        .filter(|id| *id != 0)
                        .collect(),
                    summary: layer.summary.clone(),
                    opacity: layer.opacity as f32,
                    outline: layer.outline,
                    isolate: layer.isolate,
                    color_domain: layer.color_domain.clone(),
                })
                .collect(),
            label_cache,
            source_plan_cache,
        })));
    });
    // Only this pane's slab; other slot edits do not rebuild its source.
    let slab = Memo::new(move |_| session.resources.presentation().pane_slot(pane_id.0).slab);
    let source = Signal::derive_local(move || {
        let (focus_in_plane, zoom) = camera.get();
        let slab = slab.get();
        let plane_cut = cut.get();
        let content = content.get()?;
        Some((
            RawPlaneState {
                content,
                focus: {
                    let mut focus = [0.0; 3];
                    focus[h_axis] = focus_in_plane[0];
                    focus[v_axis] = focus_in_plane[1];
                    // Projection uses the visible axes; source-layer priority may additionally
                    // transform the full point, for which the current integer slice is the right
                    // representative coordinate.
                    focus[cut_axis] = f64::from(plane_cut) + 0.5;
                    focus
                },
                zoom,
                slab,
            },
            plane_cut,
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source pane_id=pane_id/> }
}
