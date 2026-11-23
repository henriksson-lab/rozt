//! Knots of three-axis displacement fields. Every orthogonal pane shows the knot layer nearest
//! its cut along the pane's normal axis; a knot is dragged in the pane plane while its displayed
//! position along the normal is kept. Two-axis fields use the in-plane tools of the parent module.

use super::{apply_local, commit, editable_layer, push_undo, reference_layer, DeformationEditor, KnotGlyph, LayerFrame};
use crate::app::application::session::Session;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::plane_warp::{displayed_position3, solve_knot3_fold_safe};
use leptos::prelude::*;
use newvolim_protocol::{BSplineDisplacementV1, KnotIndex, LayerChannelSummary, OrthogonalPlane as Plane};

const MAX_DRAWN_KNOTS: usize = 4096;

#[derive(Clone, Debug)]
pub(super) struct VolumeKnotDrag {
    layer_id: u64,
    instance: String,
    pointer_id: i32,
    plane: Plane,
    knot: KnotIndex,
    start: BSplineDisplacementV1,
    /// Displayed knot minus pointer at the start, along the field axes. For the axis the pane
    /// cuts, the pointer coordinate is the cut, so the knot keeps its displayed depth.
    offset: [f64; 3],
    moved: bool,
}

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

/// Start dragging a knot of a three-axis field. `None` = not a three-axis field here.
pub(super) fn begin(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    viewport: PlaneViewport,
    at: [f64; 2],
    pointer_id: i32,
) -> Option<bool> {
    let layers = session.resources.workspace().layers.get_untracked();
    let target = editor.target.get_untracked();
    let layer = editable_layer(&layers, target.as_deref())?;
    let reference = reference_layer(&layers)?;
    let field = layer.deformation.as_ref()?.field.clone();
    let axes = field.field_axes().ok()?;
    if axes.len() != 3 {
        return None;
    }
    let (glyphs, _) = super::glyphs(layer, reference, plane, viewport.cut, viewport.unclipped_bounds())?;
    let radius = viewport.isotropic_pixel_radius(9.0);
    let hit = glyphs
        .into_iter()
        .map(|glyph| ((glyph.handle[0] - at[0]).hypot(glyph.handle[1] - at[1]), glyph))
        .filter(|(distance, _)| *distance <= radius)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, glyph)| [glyph.j, glyph.i, glyph.k]);
    let Some(knot) = hit else {
        return Some(false);
    };
    let frame = LayerFrame::new(layer, reference, plane, viewport.cut);
    let pointer = field_point(frame, &axes, at);
    let shown = displayed_position3(&field, field.knot_position3(knot));
    editor.volume_drag.set_value(Some(VolumeKnotDrag {
        layer_id: layer.layer_id,
        instance: layer.instance_id.clone(),
        pointer_id,
        plane,
        knot,
        start: field,
        offset: std::array::from_fn(|d| shown[d] - pointer[d]),
        moved: false,
    }));
    editor.hovered.set(Some((layer.layer_id, knot[1], knot[0])));
    Some(true)
}

/// Continue a three-axis knot drag. Returns true if the event belonged to one.
pub(super) fn drag(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    viewport: Option<PlaneViewport>,
    at: [f64; 2],
    pointer_id: i32,
) -> bool {
    let Some(mut drag) = editor.volume_drag.get_value() else {
        return false;
    };
    if drag.pointer_id != pointer_id || drag.plane != plane {
        return true;
    }
    let Some(viewport) = viewport else {
        return true;
    };
    let layers = session.resources.workspace().layers.get_untracked();
    let (Some(layer), Some(reference)) = (
        layers.iter().find(|layer| layer.layer_id == drag.layer_id),
        reference_layer(&layers),
    ) else {
        return true;
    };
    let Ok(axes) = drag.start.field_axes() else {
        return true;
    };
    let frame = LayerFrame::new(layer, reference, plane, viewport.cut);
    let pointer = field_point(frame, &axes, at);
    let target: [f64; 3] = std::array::from_fn(|d| pointer[d] + drag.offset[d]);
    let (field, clamped) = solve_knot3_fold_safe(&drag.start, drag.knot, target);
    let held = clamped.then(|| (drag.instance.clone(), drag.knot[1], drag.knot[0]));
    if editor.clamped.get_untracked() != held {
        editor.clamped.set(held);
    }
    drag.moved = true;
    editor.volume_drag.set_value(Some(drag.clone()));
    apply_local(session, editor, drag.layer_id, field);
    true
}

/// Finish a three-axis knot drag: record the start grid for Undo and commit.
pub(super) fn end(session: Session, editor: DeformationEditor, pointer_id: i32) -> bool {
    let Some(drag) = editor.volume_drag.get_value() else {
        return false;
    };
    if drag.pointer_id != pointer_id {
        return true;
    }
    editor.volume_drag.set_value(None);
    if !drag.moved {
        return true;
    }
    let current = session
        .resources
        .workspace()
        .layers
        .get_untracked()
        .iter()
        .find(|layer| layer.layer_id == drag.layer_id)
        .and_then(|layer| layer.deformation.as_ref())
        .map(|deformation| deformation.field.clone());
    if let Some(field) = current {
        push_undo(session, editor, drag.layer_id, drag.start);
        commit(session, editor, drag.layer_id, Some(field), "knot drag");
    }
    true
}

/// Abandon a three-axis knot drag, restoring its start grid.
pub(super) fn cancel(session: Session, editor: DeformationEditor) {
    if let Some(drag) = editor.volume_drag.get_value() {
        editor.volume_drag.set_value(None);
        if drag.moved {
            apply_local(session, editor, drag.layer_id, drag.start);
        }
    }
}
