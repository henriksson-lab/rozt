//! Shared raw-plane canvas adapter.

use crate::api::OrthogonalPlane as Plane;
use crate::api::SourceChunkValues;
use crate::app::application::session::Session;
use crate::app::core::plane_support::label_supports_plane;
use crate::app::services::raw_plane_pipeline::{
    RawLabelLayer, RawPlaneState, RawPlaneTile, RawTextureValues,
};
use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_scene::qupath::Annotation;
use wasm_bindgen::prelude::*;

pub(in crate::app) use super::raw_plane_annotations::{
    annotation_z_fade, closest_annotation_edge, implicitly_inspects_lineage,
    is_rectangle_annotation, move_annotation_drag, selected_handle,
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
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = hasTexture)]
    fn plane_webgl_has_texture(canvas: &web_sys::HtmlCanvasElement, key: &str) -> bool;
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

mod raw_plane_surface;
pub(in crate::app) use raw_plane_surface::RawPlaneSurface;

#[component]
pub(in crate::app) fn RawPlaneCanvas(
    plane: Plane,
    cut: Signal<u32>,
    pane_id: PaneId,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let source = Signal::derive_local(move || {
        let dataset = session.dataset.get()?;
        let shape_xyz = session.resources.workspace().voxel_shape.get()?;
        let current_label_layers = session.resources.features().label_layers().get();
        let current_hovered_labels = session.resources.features().hovered_labels().get();
        let _ = session.layout_tick.get();
        let batch_generation = session.resources.runtime().tile_generation().get();
        let workspace_identity = session.resources.workspace().identity.get()?;
        let owner = session.resources.with_tabs(|owners| owners.current());
        let (cache, label_cache, source_plan_cache) = session
            .resources
            .dataset_caches_or_create(owner.id.authority.clone());
        let render_stream =
            newvolim_protocol::RenderStreamId::workspace_pane(workspace_identity.token, pane_id.0);
        Some((
            RawPlaneState {
                tab_id: owner.id.clone(),
                origin: session.origin.get(),
                dataset,
                canonical_dataset_id: owner.id.authority.dataset_id.clone(),
                publication: workspace_identity.publication,
                source_revision: session.resources.workspace().source_revision.get(),
                render_client: owner.render_client()?,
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
                focus: session.resources.workspace().focus.get(),
                zoom: *session.resources.workspace().zoom_2d.get().get(plane),
                timepoint: session.resources.workspace().timepoint.get(),
                batch_generation,
                render_stream,
                owner_token: session
                    .resources
                    .with_tabs(|owners| owners.active().map(|owner| owner.request_token())),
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
            },
            cut.get(),
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source/> }
}

pub(super) fn texture_resident(canvas: &web_sys::HtmlCanvasElement, key: &str) -> bool {
    plane_webgl_has_texture(canvas, key)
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
