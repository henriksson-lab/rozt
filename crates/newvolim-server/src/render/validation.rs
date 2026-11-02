#[cfg(test)]
use std::path::Path;

use newvolim_protocol::RenderView;

use crate::http::limits::MAX_FRAME_PIXELS;
#[cfg(test)]
use newvolim_io::{read_array_info, read_dataset_metadata};

#[cfg(test)]
pub(crate) fn dataset_xyz_extent(root: &Path) -> Result<[u32; 3], String> {
    let metadata = read_dataset_metadata(root).map_err(|error| error.to_string())?;
    let multiscale = metadata
        .multiscales
        .first()
        .ok_or_else(|| "dataset has no OME-NGFF multiscale".to_owned())?;
    let level = multiscale
        .datasets
        .first()
        .ok_or_else(|| "multiscale has no dataset level".to_owned())?;
    let array = read_array_info(root, &level.path).map_err(|error| error.to_string())?;
    let mut xyz = [0_u32; 3];
    for (output_axis, name) in ["x", "y", "z"].into_iter().enumerate() {
        let input_axis = multiscale
            .axes
            .iter()
            .position(|axis| axis.name.eq_ignore_ascii_case(name));
        if name == "z" && input_axis.is_none() {
            xyz[output_axis] = 1;
            continue;
        }
        let input_axis = input_axis.ok_or_else(|| format!("multiscale is missing {name} axis"))?;
        xyz[output_axis] = array
            .shape
            .get(input_axis)
            .copied()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value != 0)
            .ok_or_else(|| format!("{name} axis does not have a nonzero u32 extent"))?;
    }
    Ok(xyz)
}

pub(crate) fn validate_frame_extent(width: u32, height: u32) -> Result<(), String> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "requested frame is {pixels} pixels; limit is {MAX_FRAME_PIXELS}"
        ));
    }
    Ok(())
}

/// Bound aggregate renderer output before a request enters the single Palace queue. An
/// orthogonal reply contains three independently allocated PNG frames, so treating it as one
/// frame would let a client bypass the same memory/backpressure limit applied to volume views.
pub(crate) fn validate_render_extent(
    width: u32,
    height: u32,
    view: RenderView,
) -> Result<(), String> {
    if view == RenderView::Volume {
        return validate_frame_extent(width, height);
    }
    let multiplier = match view {
        RenderView::Volume => 1,
        RenderView::Orthogonal => 3,
    };
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(multiplier))
        .ok_or_else(|| {
            "requested frame dimensions overflow the aggregate pixel budget".to_owned()
        })?;
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "requested {view:?} output is {pixels} pixels; aggregate limit is {MAX_FRAME_PIXELS}"
        ));
    }
    Ok(())
}
