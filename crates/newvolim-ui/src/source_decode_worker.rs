//! Rust half of the dedicated RZC1 worker boundary.

use js_sys::{Array, Float32Array, Object, Reflect, Uint16Array, Uint32Array, Uint8Array};
use wasm_bindgen::prelude::*;

/// Validate and decode one RZC1 reply inside a worker.
///
/// The returned typed arrays own ordinary JS `ArrayBuffer`s so the mechanical worker bootstrap
/// can transfer them to the UI thread without cloning.  Scientific request authority is never
/// interpreted here; the UI matches the echoed typed authority token before accepting a result.
#[wasm_bindgen]
pub fn decode_source_chunks_in_worker(
    bytes: Uint8Array,
    expected: u32,
) -> Result<JsValue, JsValue> {
    let mut wire = vec![0_u8; bytes.length() as usize];
    bytes.copy_to(&mut wire);
    let decoded = newvolim_protocol::decode_source_chunks_binary(&wire, expected as usize)
        .map_err(|message| JsValue::from_str(&message))?;
    let result = Object::new();
    let chunks = Array::new();
    let scalar = decoded.first().map_or(0_u32, |values| match values {
        newvolim_protocol::SourceChunkValues::U8(_) => 1,
        newvolim_protocol::SourceChunkValues::U16(_) => 2,
        newvolim_protocol::SourceChunkValues::U32(_) => 3,
        newvolim_protocol::SourceChunkValues::F32(_) => 4,
    });
    for values in decoded {
        let value: JsValue = match values {
            newvolim_protocol::SourceChunkValues::U8(values) => {
                Uint8Array::from(&values[..]).into()
            }
            newvolim_protocol::SourceChunkValues::U16(values) => {
                Uint16Array::from(&values[..]).into()
            }
            newvolim_protocol::SourceChunkValues::U32(values) => {
                Uint32Array::from(&values[..]).into()
            }
            newvolim_protocol::SourceChunkValues::F32(values) => {
                Float32Array::from(&values[..]).into()
            }
        };
        chunks.push(&value);
    }
    Reflect::set(&result, &"scalar".into(), &scalar.into())?;
    Reflect::set(&result, &"chunks".into(), &chunks)?;
    Ok(result.into())
}
