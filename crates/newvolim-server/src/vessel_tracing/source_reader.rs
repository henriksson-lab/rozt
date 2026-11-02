//! Scalar decoding used by the bounded vessel-tracing source reader.

pub(super) fn decode_scalar(bytes: &[u8], dtype: &str) -> Result<Vec<f32>, String> {
    macro_rules! decode {
        ($width:expr, $scalar:ty) => {
            Ok(bytes
                .chunks_exact($width)
                .map(|chunk| <$scalar>::from_le_bytes(chunk.try_into().unwrap()) as f32)
                .collect())
        };
    }
    match dtype {
        "uint8" | "|u1" | "u1" => Ok(bytes.iter().map(|&value| value as f32).collect()),
        "uint16" | "<u2" | "u2" => decode!(2, u16),
        "int16" | "<i2" | "i2" => decode!(2, i16),
        "float32" | "<f4" | "f4" => decode!(4, f32),
        "float64" | "<f8" | "f8" => decode!(8, f64),
        _ => Err(format!("tracing does not support intensity dtype {dtype}")),
    }
}
