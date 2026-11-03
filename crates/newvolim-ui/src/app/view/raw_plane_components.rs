//! Shared raw-plane canvas adapter.

use crate::app::application::session::Session;
use crate::app::core::plane_support::label_supports_plane;
use crate::app::services::raw_plane_pipeline::{
    RawLabelLayer, RawPlaneContent, RawPlaneState, RawPlaneTile, RawTextureValues,
};
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::SourceChunkValues;
use newvolim_scene::authoring::Annotation;
use std::rc::Rc;
use wasm_bindgen::prelude::*;

use super::input_policy::implicitly_inspects_lineage;
use super::raw_plane_annotations::{
    annotation_z_fade, closest_annotation_edge, is_rectangle_annotation, move_annotation_drag,
    selected_handle,
};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = draw, catch)]
    fn plane_webgl_draw(
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        tiles: js_sys::Array,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = camera, catch)]
    fn plane_webgl_camera(
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        origin_x: f32,
        origin_y: f32,
        u_x: f32,
        u_y: f32,
        v_x: f32,
        v_y: f32,
    ) -> Result<bool, JsValue>;
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = hasTexture)]
    fn plane_webgl_has_texture(canvas: &web_sys::HtmlCanvasElement, key: &str) -> bool;
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = snapshot)]
    fn plane_webgl_snapshot(reset: bool) -> JsValue;
}

pub(super) fn renderer_diagnostics_json() -> Result<String, String> {
    js_sys::JSON::stringify(&plane_webgl_snapshot(false))
        .map_err(|error| {
            error
                .as_string()
                .unwrap_or_else(|| "renderer diagnostics could not be serialized".to_owned())
        })?
        .as_string()
        .ok_or_else(|| "renderer diagnostics did not serialize as text".to_owned())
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
    let (h_axis, v_axis, cut_axis) = plane.axes();
    // Workspace focus and zoom are deliberately stored as joined values so one atomic command can
    // update linked views. A raw reactive read of those containers, however, woke every expensive
    // pane-source builder for an XY-only zoom. This equality-filtered projection is the boundary:
    // downstream work runs only when this pane's two visible axes or its own zoom changed.
    let camera = Memo::new(move |_| {
        let focus = session.resources.workspace().focus.get();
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
    let source = Signal::derive_local(move || {
        let (focus_in_plane, zoom) = camera.get();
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
            },
            plane_cut,
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source/> }
}

pub(super) fn texture_resident(canvas: &web_sys::HtmlCanvasElement, key: &str) -> bool {
    plane_webgl_has_texture(canvas, key)
}

pub(super) fn present_raw_plane_camera(
    canvas: &web_sys::HtmlCanvasElement,
    width: u32,
    height: u32,
    frame: [f32; 6],
) -> Result<bool, String> {
    plane_webgl_camera(
        canvas, width, height, frame[0], frame[1], frame[2], frame[3], frame[4], frame[5],
    )
    .map_err(|error| {
        error
            .as_string()
            .unwrap_or_else(|| format!("WebGL plane camera update failed: {error:?}"))
    })
}

pub(super) fn present_raw_plane_tiles(
    canvas: &web_sys::HtmlCanvasElement,
    width: u32,
    height: u32,
    tiles: &[RawPlaneTile],
    upload: bool,
) -> Result<(), String> {
    let js_tiles = js_sys::Array::new();
    for tile in tiles {
        let webgl_key = tile.key.webgl_key();
        let object = js_sys::Object::new();
        let set = |name: &str, value: &JsValue| {
            js_sys::Reflect::set(&object, &JsValue::from_str(name), value)
                .expect("plain WebGL tile property is writable");
        };
        set("key", &JsValue::from_str(&webgl_key));
        let needs_upload = upload && !plane_webgl_has_texture(canvas, &webgl_key);
        match &tile.values {
            RawTextureValues::Source(values) => match values.as_ref() {
                SourceChunkValues::U8(values) => {
                    set("kind", &JsValue::from_str("intensity-u8"));
                    if needs_upload {
                        set("data", &js_sys::Uint8Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::U16(values) => {
                    set("kind", &JsValue::from_str("intensity-u16"));
                    if needs_upload {
                        set("data", &js_sys::Uint16Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::U32(values) => {
                    set("kind", &JsValue::from_str("intensity-u32"));
                    if needs_upload {
                        set("data", &js_sys::Uint32Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::F32(values) => {
                    set("kind", &JsValue::from_str("intensity-float"));
                    if needs_upload {
                        set(
                            "data",
                            &js_sys::Float32Array::from(values.as_slice()).into(),
                        );
                    }
                }
            },
            RawTextureValues::Label(values) => {
                set("kind", &JsValue::from_str("label"));
                if needs_upload {
                    if let Some(values) = values {
                        set("data", &js_sys::Uint32Array::from(values.as_ref()).into());
                    }
                }
            }
        }
        set("width", &JsValue::from_f64(f64::from(tile.width)));
        set("height", &JsValue::from_f64(f64::from(tile.height)));
        for (name, value) in ["originX", "originY", "uX", "uY", "vX", "vY"]
            .into_iter()
            .zip(tile.screen_frame)
        {
            set(name, &JsValue::from_f64(f64::from(value)));
        }
        for (name, value) in [
            "worldOriginX",
            "worldOriginY",
            "worldUX",
            "worldUY",
            "worldVX",
            "worldVY",
        ]
        .into_iter()
        .zip(tile.world_frame)
        {
            set(name, &JsValue::from_f64(value));
        }
        set("black", &JsValue::from_f64(f64::from(tile.window[0])));
        set("white", &JsValue::from_f64(f64::from(tile.window[1])));
        for (name, value) in ["red", "green", "blue"].into_iter().zip(tile.color) {
            set(name, &JsValue::from_f64(f64::from(value)));
        }
        set("opacity", &JsValue::from_f64(f64::from(tile.opacity)));
        set("inverted", &JsValue::from_bool(tile.inverted));
        set("outline", &JsValue::from_bool(tile.outline));
        set(
            "uvRect",
            &js_sys::Float32Array::from(tile.uv_rect.as_slice()).into(),
        );
        js_tiles.push(&object);
    }
    plane_webgl_draw(canvas, width, height, js_tiles)
        .map(|_| ())
        .map_err(|error| {
            error
                .as_string()
                .or_else(|| {
                    js_sys::Reflect::get(&error, &JsValue::from_str("message"))
                        .ok()
                        .and_then(|message| message.as_string())
                })
                .unwrap_or_else(|| format!("WebGL plane draw failed: {error:?}"))
        })
}
