//! Dataset-local label images, object tables, and atlas metadata.
//!
//! The image renderer treats intensities as floats. Labels deliberately use a separate path so
//! an id above 2^24 is never rounded on its way to picking, outlining, or an atlas lookup.

#[cfg(test)]
use std::path::Path;

use newvolim_protocol::OrthogonalPlane;
#[cfg(test)]
use newvolim_protocol::{FrameGate, GatePlotKind, PolygonGate, RangeGate, TrackGate};
#[cfg(test)]
use ngff_label_map::ScopedId;
use ngff_object_table::{DType as NativeDType, TableReader as NativeTableReader};

mod dense_label_edits;
mod label_metadata;
mod measured_features;
mod overlay_loader;
mod table_metadata;
#[cfg(test)]
use store::segment_map;

#[cfg(test)]
pub(crate) use segment_map::fixture as segment_map_fixture;
#[cfg(test)]
pub(crate) use segment_map::split_fixture as segment_map_split_fixture;

mod model;
use self::model::LabelLayer;
#[cfg(test)]
use self::model::{ObjectTable, ReviewDisk, ReviewFlags};
mod operations;
#[cfg(test)]
use operations::decimation_threshold;

#[cfg(test)]
impl ReviewDisk {
    pub(super) fn flags(&self, id: u64, timepoint: Option<u32>) -> ReviewFlags {
        timepoint
            .and_then(|timepoint| {
                self.scoped_states
                    .get(&ScopedId::at_time(timepoint, id))
                    .copied()
            })
            .or_else(|| self.states.get(&id).copied())
            .unwrap_or_default()
    }
}

#[cfg(test)]
pub(super) enum LabelReviewFilter<'a> {
    Objects(
        &'a ObjectTable,
        ReviewDisk,
        bool,
        Option<Vec<bool>>,
        Option<Vec<bool>>,
    ),
    Labels(ReviewDisk, bool),
}

pub(crate) mod store;

#[allow(clippy::too_many_arguments)]
fn render_staged_label_plane_tile(
    label: &LabelLayer,
    plane: OrthogonalPlane,
    level: usize,
    cut: u32,
    tile_u: u32,
    tile_v: u32,
    edge: u32,
    outline: bool,
    opacity: f32,
) -> Result<Vec<u8>, String> {
    let level = level.min(label.paths.len().saturating_sub(1));
    let shape = label.levels[level];
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let x0 = tile_u.saturating_mul(edge);
    let y0 = tile_v.saturating_mul(edge);
    if x0 >= shape[h_axis] || y0 >= shape[v_axis] {
        return Err("label tile lies outside the staged array".into());
    }
    let width = edge.min(shape[h_axis] - x0);
    let height = edge.min(shape[v_axis] - y0);
    let halo_x0 = x0.saturating_sub(1);
    let halo_y0 = y0.saturating_sub(1);
    let halo_x1 = (x0 + width + 1).min(shape[h_axis]);
    let halo_y1 = (y0 + height + 1).min(shape[v_axis]);
    let scaled_cut =
        ((cut as u64 * shape[cut_axis] as u64) / label.levels[0][cut_axis].max(1) as u64) as u32;
    let (ids, halo_width, _) = read_label_plane_region(
        label,
        level,
        plane,
        halo_x0,
        halo_y0,
        halo_x1 - halo_x0,
        halo_y1 - halo_y0,
        scaled_cut,
        0,
    )?;
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut rgba = vec![0_u8; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let hx = (x0 + x - halo_x0) as usize;
            let hy = (y0 + y - halo_y0) as usize;
            let id = ids[hy * halo_width as usize + hx];
            if id == 0 {
                continue;
            }
            if outline {
                let at = |xx: isize, yy: isize| -> u64 {
                    if xx < 0 || yy < 0 || xx >= halo_width as isize {
                        0
                    } else {
                        ids.get(yy as usize * halo_width as usize + xx as usize)
                            .copied()
                            .unwrap_or(0)
                    }
                };
                if at(hx as isize - 1, hy as isize) == id
                    && at(hx as isize + 1, hy as isize) == id
                    && at(hx as isize, hy as isize - 1) == id
                    && at(hx as isize, hy as isize + 1) == id
                {
                    continue;
                }
            }
            let color = label
                .colors
                .get(&id)
                .copied()
                .unwrap_or_else(|| hashed_color(id));
            let out = (y as usize * width as usize + x as usize) * 4;
            rgba[out..out + 3].copy_from_slice(&color[..3]);
            rgba[out + 3] = ((alpha as u16 * color[3] as u16) / 255) as u8;
        }
    }
    let frame = palace_png::RgbaFrame::new(width, height, rgba).map_err(|e| e.to_string())?;
    Ok(palace_png::encode_rgba(&frame))
}

mod segmentation_summary;

mod discovery;
use discovery::{hashed_color, read_label_plane_region};
mod object_io;
#[cfg(test)]
use object_io::read_csv_table_with_identity;
#[cfg(test)]
use object_io::read_object_cache;

#[cfg(test)]
fn read_csv_table(path: &Path, name: String) -> Result<ObjectTable, String> {
    read_csv_table_with_identity(path, name, None)
}

#[cfg(test)]
mod tests;
