//! Thin browser adapter around the JavaScript WebGPU scene renderer.

use crate::app::services::http_client::js_error;
use leptos::prelude::window;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "newvolimSceneWebGpu"], js_name = dispatch, catch)]
    async fn scene_webgpu_dispatch(
        pages: js_sys::Array,
        scene_data: js_sys::Uint32Array,
        rays: js_sys::Uint32Array,
        params: js_sys::Uint32Array,
        request_capacity: u32,
        output_words: u32,
        workgroups: u32,
    ) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = ["window", "newvolimSceneWebGpu"], js_name = present, catch)]
    pub(in crate::app) async fn scene_webgpu_present(
        canvas: &web_sys::HtmlCanvasElement,
        rgba: js_sys::Uint8ClampedArray,
        width: u32,
        height: u32,
    ) -> Result<(), JsValue>;
}

pub(in crate::app) fn install_shader() -> Result<(), String> {
    let module = js_sys::Reflect::get(&window(), &JsValue::from_str("newvolimSceneWebGpu"))
        .map_err(js_error)?;
    if module.is_undefined() {
        return Err("scene-webgpu.js did not load".into());
    }
    let installed =
        js_sys::Reflect::get(&module, &JsValue::from_str("shader")).map_err(js_error)?;
    if installed.is_null() || installed.is_undefined() {
        js_sys::Reflect::set(
            &module,
            &JsValue::from_str("shader"),
            &JsValue::from_str(palace_core::gpu::SCENE_DVR_SHADER),
        )
        .map_err(js_error)?;
    }
    Ok(())
}

pub(in crate::app) async fn dispatch_on_gpu(
    dispatch: &palace_core::gpu::SceneDvrDispatch,
) -> Result<(Vec<u32>, Vec<u32>), String> {
    let pages = js_sys::Array::new();
    for page in &dispatch.pages {
        pages.push(&js_sys::Uint32Array::from(&page[..]));
    }
    let result = scene_webgpu_dispatch(
        pages,
        js_sys::Uint32Array::from(&dispatch.scene_data[..]),
        js_sys::Uint32Array::from(&dispatch.rays[..]),
        js_sys::Uint32Array::from(&dispatch.params[..]),
        dispatch.request_capacity as u32,
        dispatch.output_words as u32,
        dispatch.workgroups,
    )
    .await
    .map_err(js_error)?;
    let field = |name: &str| -> Result<Vec<u32>, String> {
        js_sys::Reflect::get(&result, &JsValue::from_str(name))
            .map_err(js_error)?
            .dyn_into::<js_sys::Uint32Array>()
            .map(|array| array.to_vec())
            .map_err(|_| format!("dispatch result has no {name} words"))
    };
    let output = field("output")?;
    let requests = field("requests")?;
    if output.len() != dispatch.output_words || requests.len() != dispatch.request_capacity {
        return Err("dispatch returned buffers of the wrong size".into());
    }
    Ok((output, requests))
}

pub(in crate::app) fn projected_annotations_from_words(
    words: &[u32],
) -> Result<Vec<palace_core::gpu::ProjectedAnnotationPrimitive>, String> {
    if !words.len().is_multiple_of(13) {
        return Err("annotation projection has an incomplete record".into());
    }
    words
        .chunks_exact(13)
        .map(|record| {
            let color = record[2].to_be_bytes();
            let color = [color[1], color[2], color[3]];
            let vertices: [[f32; 3]; 3] = std::array::from_fn(|index| {
                std::array::from_fn(|axis| f32::from_bits(record[4 + index * 3 + axis]))
            });
            let id = u64::from(record[1]);
            let primitive = match record[0] {
                1 => palace_core::gpu::ProjectedAnnotationPrimitive::point(
                    id,
                    color,
                    f32::from_bits(record[3]),
                    vertices[0],
                ),
                2 => palace_core::gpu::ProjectedAnnotationPrimitive::segment(
                    id,
                    color,
                    f32::from_bits(record[3]),
                    vertices[0],
                    vertices[1],
                ),
                3 => palace_core::gpu::ProjectedAnnotationPrimitive::triangle(id, color, vertices),
                _ => return Err("annotation projection has an unknown primitive kind".into()),
            };
            primitive
                .and_then(|primitive| {
                    primitive.with_opacity(1.0 - (record[2] >> 24) as f32 / 255.0)
                })
                .ok_or_else(|| "annotation projection contains invalid coordinates".into())
        })
        .collect()
}
