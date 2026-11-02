//! Stable default colours for analysis overlays.
//!
//! Image channels usually occupy the most obvious saturated RGB colours. Overlay defaults are
//! therefore assigned as a set, with the channel colours reserved first. Candidates start with
//! the Okabe-Ito and Paul Tol families and are selected by their worst perceptual separation in
//! normal vision and three simulated colour-vision deficiencies.

use std::collections::HashMap;

/// Bright colours that remain legible over the viewer's dark image background. The first eight
/// are the small, strongly differentiated set; later entries extend it for datasets with many
/// overlay layers. At high counts the layer name and visibility controls remain the authoritative
/// identity because no large palette is reliably distinguishable by colour alone.
const CANDIDATES: [[u8; 3]; 28] = [
    [230, 159, 0],
    [86, 180, 233],
    [0, 158, 115],
    [240, 228, 66],
    [0, 114, 178],
    [213, 94, 0],
    [204, 121, 167],
    [238, 102, 119],
    [102, 204, 238],
    [34, 136, 51],
    [204, 187, 68],
    [170, 51, 119],
    [68, 119, 170],
    [51, 187, 238],
    [0, 153, 136],
    [238, 119, 51],
    [238, 51, 119],
    [187, 187, 187],
    [255, 170, 187],
    [153, 221, 255],
    [68, 187, 153],
    [187, 204, 51],
    [255, 221, 170],
    [221, 204, 255],
    [255, 128, 0],
    [128, 200, 255],
    [0, 205, 170],
    [255, 105, 180],
];

/// Assign one deterministic colour per key while avoiding `reserved` colours and the colours
/// already assigned in this call. Key sorting makes the result independent of server ordering.
pub fn assign_distinct_colors<'a>(
    keys: impl IntoIterator<Item = &'a str>,
    reserved: impl IntoIterator<Item = [u8; 3]>,
) -> HashMap<String, [u8; 3]> {
    let mut keys = keys.into_iter().map(str::to_owned).collect::<Vec<_>>();
    keys.sort();
    keys.dedup();

    // Dark and light scene content are also colours an overlay should not collapse into.
    let mut used = reserved.into_iter().collect::<Vec<_>>();
    used.extend([[0, 0, 0], [255, 255, 255]]);
    let mut available = CANDIDATES.to_vec();
    let mut assigned = HashMap::with_capacity(keys.len());
    for key in keys {
        if available.is_empty() {
            // More layers than perceptually useful colours: repeat deterministically. The UI's
            // layer name and visibility switch carry identity once colour capacity is exhausted.
            let index = stable_hash(&key) as usize % CANDIDATES.len();
            assigned.insert(key, CANDIDATES[index]);
            continue;
        }
        let offset = stable_hash(&key) as usize % available.len();
        let (index, _) = available
            .iter()
            .enumerate()
            .map(|(index, color)| {
                let separation = used
                    .iter()
                    .map(|other| worst_case_distance(*color, *other))
                    .fold(f64::INFINITY, f64::min);
                // The tiny stable term breaks equal-score ties without relying on manifest order.
                let tie = ((index + available.len() - offset) % available.len()) as f64 * 1e-9;
                (index, separation - tie)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("the palette is non-empty");
        let color = available.remove(index);
        used.push(color);
        assigned.insert(key, color);
    }
    assigned
}

fn stable_hash(text: &str) -> u32 {
    text.as_bytes()
        .iter()
        .fold(2_166_136_261_u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(16_777_619)
        })
}

fn worst_case_distance(a: [u8; 3], b: [u8; 3]) -> f64 {
    vision_variants(a)
        .into_iter()
        .zip(vision_variants(b))
        .map(|(a, b)| {
            let dl = (a[0] - b[0]) * 1.35;
            (dl * dl + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
        })
        .fold(f64::INFINITY, f64::min)
}

fn vision_variants(rgb: [u8; 3]) -> [[f64; 3]; 4] {
    let linear = rgb.map(|component| {
        let value = f64::from(component) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    // Full-severity Machado-style linear-RGB transforms. Selection uses the minimum distance
    // across these views, so a colour pair that collapses in any one view is penalized.
    const MATRICES: [[[f64; 3]; 3]; 4] = [
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        [
            [0.152_286, 1.052_583, -0.204_868],
            [0.114_503, 0.786_281, 0.099_216],
            [-0.003_882, -0.048_116, 1.051_998],
        ],
        [
            [0.367_322, 0.860_646, -0.227_968],
            [0.280_085, 0.672_501, 0.047_413],
            [-0.011_820, 0.042_940, 0.968_881],
        ],
        [
            [1.255_528, -0.076_749, -0.178_779],
            [-0.078_411, 0.930_809, 0.147_602],
            [0.004_733, 0.691_367, 0.303_900],
        ],
    ];
    MATRICES.map(|matrix| {
        let transformed = matrix.map(|row| {
            (row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2]).clamp(0.0, 1.0)
        });
        linear_rgb_to_oklab(transformed)
    })
}

fn linear_rgb_to_oklab(rgb: [f64; 3]) -> [f64; 3] {
    let l = (0.412_221_470_8 * rgb[0] + 0.536_332_536_3 * rgb[1] + 0.051_445_992_9 * rgb[2]).cbrt();
    let m = (0.211_903_498_2 * rgb[0] + 0.680_699_545_1 * rgb[1] + 0.107_396_956_6 * rgb[2]).cbrt();
    let s = (0.088_302_461_9 * rgb[0] + 0.281_718_837_6 * rgb[1] + 0.629_978_700_5 * rgb[2]).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignments_are_stable_distinct_and_avoid_channel_colours() {
        let channels = [[0, 255, 0], [255, 0, 255], [25, 63, 255]];
        let forward = assign_distinct_colors(["beads", "cells", "surfaces"], channels);
        let reversed = assign_distinct_colors(["surfaces", "cells", "beads"], channels);
        assert_eq!(forward, reversed);
        let colors = forward.values().copied().collect::<Vec<_>>();
        assert_eq!(
            colors
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            3
        );
        assert!(colors.iter().all(|color| !channels.contains(color)));
    }
}

/// `#rrggbb` for a colour input.
pub fn color_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

pub fn parse_color_hex(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let channel = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// The colour the server gives label id `id` when the label has no colour table — and, for a
/// categorical column, the colour of that value — so a marker coloured by `track_id` and a
/// `labels/<layer>-tracks` pixel of the same track agree exactly. Must stay identical to
/// `hashed_color` in `newvolim-server`'s feature store.
pub fn hashed_color(id: u64) -> [u8; 3] {
    let mut x = id.wrapping_mul(0x9E3779B97F4A7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    [
        (80 + (x & 127)) as u8,
        (80 + ((x >> 8) & 127)) as u8,
        (80 + ((x >> 16) & 127)) as u8,
    ]
}
