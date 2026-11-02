pub fn encode_pgm(width: usize, height: usize, pixels: &[u8]) -> Result<Vec<u8>, String> {
    if pixels.len() != width * height {
        return Err("pixel count does not match PGM dimensions".into());
    }
    let mut output = format!("P5\n{width} {height}\n255\n").into_bytes();
    output.extend_from_slice(pixels);
    Ok(output)
}

/// Binary Netpbm colour output. The compute attachment is RGBA8 encoded sRGB; PPM deliberately
/// discards the alpha byte because the grayscale PGM remains the scalar-opacity compatibility
/// output while PFM carries the independent ray-distance attachment.
pub fn encode_ppm(width: usize, height: usize, pixels: &[[u8; 4]]) -> Result<Vec<u8>, String> {
    if pixels.len() != width * height {
        return Err("colour pixel count does not match PPM dimensions".into());
    }
    let mut output = format!("P6\n{width} {height}\n255\n").into_bytes();
    for pixel in pixels {
        output.extend_from_slice(&pixel[..3]);
    }
    Ok(output)
}

pub(super) fn linear_to_srgb_byte(value: f32) -> u8 {
    let encoded = if value <= 0.003_130_8 {
        12.92 * value
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (encoded.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Decodes the two IEEE-754 binary16 values produced by WGSL's `pack2x16float`. Keeping the
/// target packed avoids requiring the optional shader-f16 feature while retaining the S8
/// RGBA16Float storage contract.
pub(super) fn unpack_f16_pair(word: u32) -> [f32; 2] {
    [half_to_f32(word as u16), half_to_f32((word >> 16) as u16)]
}

pub(super) fn half_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exponent = u32::from((bits >> 10) & 0x1f);
    let fraction = u32::from(bits & 0x03ff);
    let output = match exponent {
        0 if fraction == 0 => sign,
        0 => {
            let mut fraction = fraction;
            let mut exponent = -14_i32;
            while fraction & 0x0400 == 0 {
                fraction <<= 1;
                exponent -= 1;
            }
            sign | (((exponent + 127) as u32) << 23) | ((fraction & 0x03ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (fraction << 13),
        _ => sign | ((exponent + 112) << 23) | (fraction << 13),
    };
    f32::from_bits(output)
}

/// Portable Float Map sidecar. A negative scale denotes little-endian f32, preserving `+∞`
/// exactly for rays that never crossed the first-opacity threshold.
pub fn encode_pfm(width: usize, height: usize, distances: &[f32]) -> Result<Vec<u8>, String> {
    if distances.len() != width * height {
        return Err("ray-distance count does not match PFM dimensions".into());
    }
    let mut output = format!("Pf\n{width} {height}\n-1.0\n").into_bytes();
    // PFM stores the bottom raster row first. `ray_distances` follows the top-to-bottom WGPU
    // output index, so reverse rows rather than reversing individual pixels.
    for row in distances.chunks_exact(width).rev() {
        for distance in row {
            output.extend_from_slice(&distance.to_le_bytes());
        }
    }
    Ok(output)
}
