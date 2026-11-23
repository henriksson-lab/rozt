//! Knot glyphs of three-axis displacement fields. Every orthogonal pane shows the knot layer
//! nearest its cut along the pane's normal axis; editing goes through the selection module.

use crate::app::features::deformation::{KnotGlyph, LayerFrame};
use crate::plane_warp::displayed_position3;
use newvolim_protocol::{KnotIndex, LayerChannelSummary, OrthogonalPlane as Plane};

const MAX_DRAWN_KNOTS: usize = 4096;

/// Field-axis coordinates of a pane point (third 0 for two axes).
fn field_point(frame: LayerFrame, axes: &[usize], pane: [f64; 2]) -> [f64; 3] {
    let physical = frame.physical(pane);
    std::array::from_fn(|d| axes.get(d).map_or(0.0, |axis| physical[*axis]))
}

/// Pane coordinates of a field-axis point.
fn pane_point(frame: LayerFrame, axes: &[usize], point: [f64; 3]) -> [f64; 2] {
    let mut physical = frame.physical([0.0, 0.0]);
    for (d, axis) in axes.iter().enumerate() {
        physical[*axis] = point[d];
    }
    frame.pane(physical)
}

/// Knot glyphs of a three-axis field in one pane: the knot layer nearest the cut along the
/// pane's normal. `None` when the field is not three-axis or the cut is outside the grid.
pub(super) fn glyphs(
    layer: &LayerChannelSummary,
    reference: &LayerChannelSummary,
    plane: Plane,
    cut: u32,
    bounds: [f64; 4],
    only: Option<&dyn Fn(KnotIndex) -> bool>,
) -> Option<Vec<KnotGlyph>> {
    let field = &layer.deformation.as_ref()?.field;
    let axes = field.field_axes().ok()?;
    if axes.len() != 3 {
        return None;
    }
    let (_, _, normal) = plane.axes();
    let normal_axis = axes.iter().position(|axis| *axis == normal)?;
    let frame = LayerFrame::new(layer, reference, plane, cut);
    let cut_point = field_point(frame, &axes, [0.0, 0.0]);
    let counts = field.counts();
    let nearest = ((cut_point[normal_axis] - field.origin_um[normal_axis]) / field.spacing_um[normal_axis]).round();
    if nearest < 0.0 || nearest >= counts[normal_axis] as f64 {
        return None;
    }
    let nearest = nearest as usize;
    let span = (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]);
    let mut out = Vec::new();
    for knot in field.knots().filter(|knot| knot[normal_axis] == nearest && only.is_none_or(|only| only(*knot))) {
        let position = field.knot_position3(knot);
        let base = pane_point(frame, &axes, position);
        if base[0] < bounds[0] - 0.5 * span || base[0] > bounds[2] + 0.5 * span || base[1] < bounds[1] - 0.5 * span || base[1] > bounds[3] + 0.5 * span {
            continue;
        }
        let shown = displayed_position3(field, position);
        let handle = pane_point(frame, &axes, shown);
        let margin = 0.05 * span;
        if handle[0] < bounds[0] - margin || handle[0] > bounds[2] + margin || handle[1] < bounds[1] - margin || handle[1] > bounds[3] + margin {
            continue;
        }
        let d = field.displacement3(position);
        out.push(KnotGlyph {
            i: knot[1],
            j: knot[0],
            k: knot[2],
            base,
            handle,
            magnitude_um: (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt(),
        });
        if out.len() > MAX_DRAWN_KNOTS {
            return None;
        }
    }
    Some(out)
}
