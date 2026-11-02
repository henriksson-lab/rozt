//! Browser clipboard adapter for portable viewer-position JSON.

use newvolim_protocol::OrthogonalPlane as Plane;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(tag = "view", rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::app) enum ClipboardViewPosition {
    #[serde(rename = "2d")]
    TwoD {
        plane: Plane,
        focus: [f64; 3],
        zoom: f64,
        timepoint: u32,
    },
    #[serde(rename = "3d")]
    ThreeD {
        focus: [f64; 3],
        zoom: f32,
        orientation: [f32; 4],
        roll_degrees: f32,
        timepoint: u32,
    },
}

fn js_message(value: JsValue) -> String {
    value.as_string().unwrap_or_else(|| format!("{value:?}"))
}

pub(in crate::app) async fn write_browser_clipboard(text: &str) -> Result<(), String> {
    let window = web_sys::window().ok_or_else(|| "browser window is unavailable".to_owned())?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
        .map_err(js_message)?;
    let clipboard =
        js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")).map_err(js_message)?;
    if clipboard.is_null() || clipboard.is_undefined() {
        return Err("browser clipboard is unavailable".into());
    }
    let method = js_sys::Reflect::get(&clipboard, &JsValue::from_str("writeText"))
        .map_err(js_message)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "browser clipboard cannot write text".to_owned())?;
    let promise = method
        .call1(&clipboard, &JsValue::from_str(text))
        .map_err(js_message)?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "browser clipboard write did not return a promise".to_owned())?;
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(js_message)?;
    Ok(())
}

/// Compatibility path for plain-HTTP deployments where the modern Clipboard API is unavailable.
pub(in crate::app) fn write_legacy_browser_clipboard(text: &str) -> Result<(), String> {
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| "browser document is unavailable".to_owned())?;
    let textarea = document
        .create_element("textarea")
        .map_err(js_message)?
        .dyn_into::<web_sys::HtmlTextAreaElement>()
        .map_err(|_| "could not create clipboard field".to_owned())?;
    textarea.set_value(text);
    textarea.set_attribute("readonly", "").map_err(js_message)?;
    textarea
        .set_attribute(
            "style",
            "position:fixed;left:-10000px;top:0;width:1px;height:1px;opacity:0",
        )
        .map_err(js_message)?;
    let body = document
        .body()
        .ok_or_else(|| "browser document has no body".to_owned())?;
    body.append_child(&textarea).map_err(js_message)?;
    textarea.select();
    let copied = document
        .dyn_into::<web_sys::HtmlDocument>()
        .map_err(|_| "browser does not expose clipboard compatibility support".to_owned())?
        .exec_command("copy")
        .map_err(js_message);
    textarea.remove();
    match copied {
        Ok(true) => Ok(()),
        Ok(false) => Err("browser refused clipboard access".into()),
        Err(message) => Err(message),
    }
}

async fn read_browser_clipboard() -> Result<String, String> {
    let window = web_sys::window().ok_or_else(|| "browser window is unavailable".to_owned())?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
        .map_err(js_message)?;
    let clipboard =
        js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")).map_err(js_message)?;
    if clipboard.is_null() || clipboard.is_undefined() {
        return Err("browser clipboard is unavailable".into());
    }
    let method = js_sys::Reflect::get(&clipboard, &JsValue::from_str("readText"))
        .map_err(js_message)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "browser clipboard cannot read text".to_owned())?;
    let promise = method
        .call0(&clipboard)
        .map_err(js_message)?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "browser clipboard read did not return a promise".to_owned())?;
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(js_message)?
        .as_string()
        .ok_or_else(|| "browser clipboard did not contain text".to_owned())
}

pub(in crate::app) async fn read_view_position_text() -> Result<Option<String>, String> {
    match read_browser_clipboard().await {
        Ok(text) => Ok(Some(text)),
        Err(_) => web_sys::window()
            .ok_or_else(|| "browser window is unavailable".to_owned())?
            .prompt_with_message("Paste one-line ROZT view JSON")
            .map_err(js_message),
    }
}
