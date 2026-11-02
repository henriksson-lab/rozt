//! Sparse SAM-mask decoding, correction, coordinate conversion, and stable identity.

use super::model::OwnedSamXySlice;
use blockflow::sam::{apply_binary_mask_strokes, MaskRasterShape};
use newvolim_protocol::{OrthogonalPlane, SamMaskMode, SamMaskShape, SamMaskStroke, SamRleMask};
use sha2::{Digest, Sha256};

pub(crate) fn apply_corrections(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
) -> Result<SamRleMask, String> {
    if corrections.is_empty() {
        return Ok(mask.clone());
    }
    let mut base = decode(mask)?;
    let strokes = corrections
        .iter()
        .map(|stroke| {
            let shape = match stroke.shape {
                SamMaskShape::Brush => MaskRasterShape::Brush(stroke.radius_level_zero as f32),
                SamMaskShape::Polygon => MaskRasterShape::Polygon,
            };
            let value = match stroke.mode {
                SamMaskMode::Add => Some(true),
                SamMaskMode::Subtract => Some(false),
                SamMaskMode::Erase => None,
            };
            let points = stroke
                .points
                .iter()
                .map(|point| {
                    [
                        (point[0] - mask.origin_xy[0]) as f32,
                        (point[1] - mask.origin_xy[1]) as f32,
                    ]
                })
                .collect::<Vec<_>>();
            (shape, value, points)
        })
        .collect::<Vec<_>>();
    base = apply_binary_mask_strokes(
        &base,
        [mask.width as usize, mask.height as usize],
        [
            mask.extent_xy[0].ceil().max(1.0) as usize,
            mask.extent_xy[1].ceil().max(1.0) as usize,
        ],
        &strokes,
    )?;
    Ok(SamRleMask {
        runs: encode_binary_runs(base)?,
        ..mask.clone()
    })
}

fn decode(mask: &SamRleMask) -> Result<Vec<bool>, String> {
    let pixels = (mask.width as usize)
        .checked_mul(mask.height as usize)
        .ok_or_else(|| "SAM mask dimensions overflow".to_owned())?;
    let mut decoded = Vec::with_capacity(pixels);
    let mut foreground = false;
    for run in &mask.runs {
        let end = decoded
            .len()
            .checked_add(*run as usize)
            .filter(|end| *end <= pixels)
            .ok_or_else(|| "SAM mask RLE exceeds its dimensions".to_owned())?;
        decoded.resize(end, foreground);
        foreground = !foreground;
    }
    if decoded.len() != pixels {
        return Err("SAM mask RLE is shorter than its dimensions".into());
    }
    Ok(decoded)
}

fn encode_binary_runs(values: impl IntoIterator<Item = bool>) -> Result<Vec<u32>, String> {
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in values {
        if value == current {
            length = length.checked_add(1).ok_or("SAM mask run is too large")?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Ok(runs)
}

pub(in crate::sam) fn side_mask_as_xy_slices(
    mask: &SamRleMask,
    plane: OrthogonalPlane,
    cut_index: usize,
) -> Result<Vec<OwnedSamXySlice>, String> {
    if !matches!(plane, OrthogonalPlane::Xz | OrthogonalPlane::Yz) {
        return Err("side-mask conversion requires XZ or YZ".into());
    }
    let decoded = decode(mask)?;
    let width = mask.width as usize;
    let z0 = mask.origin_xy[1].floor().max(0.0) as usize;
    let z1 = (mask.origin_xy[1] + mask.extent_xy[1]).ceil().max(0.0) as usize;
    let mut slices = Vec::new();
    for z in z0..z1 {
        let row = (((z as f64 + 0.5 - mask.origin_xy[1]) / mask.extent_xy[1])
            * f64::from(mask.height))
        .floor()
        .clamp(0.0, f64::from(mask.height.saturating_sub(1))) as usize;
        let values = decoded[row * width..(row + 1) * width].to_vec();
        if !values.iter().any(|value| *value) {
            continue;
        }
        let (slice_width, slice_height, origin_xy, extent_xy) = match plane {
            OrthogonalPlane::Xz => (
                width,
                1,
                [mask.origin_xy[0], cut_index as f64],
                [mask.extent_xy[0], 1.0],
            ),
            OrthogonalPlane::Yz => (
                1,
                width,
                [cut_index as f64, mask.origin_xy[0]],
                [1.0, mask.extent_xy[0]],
            ),
            OrthogonalPlane::Xy => unreachable!(),
        };
        slices.push(OwnedSamXySlice {
            z,
            width: slice_width,
            height: slice_height,
            origin_xy,
            extent_xy,
            runs: encode_binary_runs(values)?,
        });
    }
    if slices.is_empty() {
        return Err("side-plane SAM mask has no foreground voxels".into());
    }
    Ok(slices)
}

pub(crate) fn digest(mask: &SamRleMask) -> String {
    let mut digest = Sha256::new();
    digest.update(b"rozt.final-binary-mask/v1\0");
    digest.update(mask.width.to_le_bytes());
    digest.update(mask.height.to_le_bytes());
    for value in mask.origin_xy.into_iter().chain(mask.extent_xy) {
        digest.update(value.to_bits().to_le_bytes());
    }
    for run in &mask.runs {
        digest.update(run.to_le_bytes());
    }
    format!("{:x}", digest.finalize())
}

pub(crate) fn correction_counts(
    proposal: &SamRleMask,
    corrected: &SamRleMask,
) -> Result<(u64, u64), String> {
    if proposal.width != corrected.width
        || proposal.height != corrected.height
        || proposal.origin_xy != corrected.origin_xy
        || proposal.extent_xy != corrected.extent_xy
    {
        return Err("corrected SAM mask changed its coordinate transform".into());
    }
    let proposal = decode(proposal)?;
    let corrected = decode(corrected)?;
    Ok(proposal.into_iter().zip(corrected).fold(
        (0, 0),
        |(added, removed), (before, after)| match (before, after) {
            (false, true) => (added + 1, removed),
            (true, false) => (added, removed + 1),
            _ => (added, removed),
        },
    ))
}
