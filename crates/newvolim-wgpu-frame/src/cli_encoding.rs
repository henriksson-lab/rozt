//! File encodings owned by the diagnostic CLI edge.
//!
//! The renderer library returns typed in-memory attachments. Netpbm/PFM serialization exists only
//! for explicit command-line exports and is intentionally absent from the reusable GPU API.

pub(crate) fn encode_pgm(width: usize, height: usize, pixels: &[u8]) -> Result<Vec<u8>, String> {
    if pixels.len() != width * height {
        return Err("pixel count does not match PGM dimensions".into());
    }
    let mut output = format!("P5\n{width} {height}\n255\n").into_bytes();
    output.extend_from_slice(pixels);
    Ok(output)
}

/// Binary Netpbm colour output. The compute attachment is RGBA8 encoded sRGB; PPM deliberately
/// discards alpha because PGM is the scalar-opacity compatibility output and PFM carries depth.
pub(crate) fn encode_ppm(
    width: usize,
    height: usize,
    pixels: &[[u8; 4]],
) -> Result<Vec<u8>, String> {
    if pixels.len() != width * height {
        return Err("colour pixel count does not match PPM dimensions".into());
    }
    let mut output = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in pixels {
        output.extend_from_slice(&pixel[..3]);
    }
    Ok(output)
}

/// Portable Float Map sidecar. A negative scale denotes little-endian f32, preserving `+∞`
/// exactly for rays that never crossed the first-opacity threshold.
pub(crate) fn encode_pfm(
    width: usize,
    height: usize,
    distances: &[f32],
) -> Result<Vec<u8>, String> {
    if distances.len() != width * height {
        return Err("ray-distance count does not match PFM dimensions".into());
    }
    let mut output = format!("Pf\n{width} {height}\n-1.0\n").into_bytes();
    for row in distances.chunks_exact(width).rev() {
        for distance in row {
            output.extend_from_slice(&distance.to_le_bytes());
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_export_encodings_preserve_dimensions_and_depth_order() {
        assert_eq!(
            encode_pgm(2, 1, &[1, 2]).unwrap(),
            b"P5\n2 1\n255\n\x01\x02"
        );
        assert_eq!(
            encode_ppm(1, 1, &[[1, 2, 3, 4]]).unwrap(),
            b"P6\n1 1\n255\n\x01\x02\x03"
        );
        let depth = encode_pfm(2, 2, &[1.0, 2.0, 3.0, f32::INFINITY]).unwrap();
        let header = b"Pf\n2 2\n-1.0\n";
        assert_eq!(&depth[..header.len()], header);
        let (bytes, remainder) = depth[header.len()..].as_chunks::<4>();
        assert!(remainder.is_empty());
        let values = bytes
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect::<Vec<_>>();
        assert_eq!(values, vec![3.0, f32::INFINITY, 1.0, 2.0]);
    }
}
