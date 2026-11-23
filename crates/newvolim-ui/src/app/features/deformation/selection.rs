//! Knot selection (rectangle or click, with add and toggle modifiers) and the crosshair gizmo that
//! translates or rotates the selection. A gesture solves the selected coefficients only
//! ([`move_knots_fold_safe`]); the fold limit scales the whole gesture back, so the selection
//! stops coherently at the limit.

use super::{
    apply_local, commit, commit_with_placement, current_placement, editable_layer, glyphs,
    hit_knot, pane_field_axes, push_snapshot, push_undo, reference_layer, DeformationEditor,
    LayerFrame, Snapshot,
};
use crate::app::application::session::Session;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::plane_warp::{displayed_position, move_knots_fold_safe, KnotMotion};
use leptos::prelude::*;
use newvolim_protocol::{
    BSplineDisplacementV1, LayerChannelSummary, OrthogonalPlane as Plane, RigidPlacement,
};
use std::collections::BTreeSet;

/// Gizmo geometry in screen pixels.
const GIZMO_RING_PX: f64 = 38.0;
const GIZMO_CENTRE_PX: f64 = 10.0;
const GIZMO_RING_TOLERANCE_PX: f64 = 7.0;

/// Pointer modifiers of a selection gesture: `add` (Shift) unions with the current selection,
/// `toggle` (Ctrl or Cmd) flips the knots inside the rectangle, `alt` moves the gizmo pivot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct KnotModifiers {
    pub(in crate::app) add: bool,
    pub(in crate::app) toggle: bool,
    pub(in crate::app) alt: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum SelectionEdit {
    All,
    None,
    Invert,
    Grow,
    Shrink,
}

/// Where a gizmo motion goes: the knots of the field, or the layer's rigid placement (the whole
/// layer moves exactly, at any angle, and the field is unchanged in the layer frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum Routing {
    Knots,
    Rigid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GizmoKind {
    Translate,
    Rotate,
    Pivot,
}

#[derive(Clone, Debug)]
pub(super) enum Gesture {
    Rect {
        pointer_id: i32,
        plane: Plane,
        instance: String,
        start: [f64; 2],
        add: bool,
        toggle: bool,
        /// Knot under the pointer at the start: a click without a rectangle selects it.
        click: Option<(usize, usize)>,
        hits: BTreeSet<(usize, usize)>,
        moved: bool,
    },
    Gizmo {
        pointer_id: i32,
        plane: Plane,
        layer_id: u64,
        instance: String,
        kind: GizmoKind,
        start: BSplineDisplacementV1,
        knots: Vec<(usize, usize)>,
        /// Displayed positions of the selected knots at the start (field-axis coordinates).
        displayed: Vec<[f64; 2]>,
        pivot: [f64; 2],
        /// Pointer at the start, field-axis coordinates.
        grab: [f64; 2],
        moved: bool,
    },
    /// A whole-layer gizmo motion routed to the rigid placement.
    Rigid {
        pointer_id: i32,
        plane: Plane,
        layer_id: u64,
        rotate: bool,
        start_field: BSplineDisplacementV1,
        start_pose: RigidPlacement,
        /// Pivot and pointer at the start, world coordinates.
        pivot_world: [f64; 3],
        grab_world: [f64; 3],
        last_pose: RigidPlacement,
        moved: bool,
    },
}

/// The knots a gizmo acts on: the selection.
fn effective_selection(
    editor: DeformationEditor,
    field: &BSplineDisplacementV1,
    selected: BTreeSet<(usize, usize)>,
    tracked: bool,
) -> BTreeSet<(usize, usize)> {
    // Routing is automatic: selecting every knot moves the whole layer (rigid placement).
    let _ = (editor, field, tracked);
    selected
}

/// Rigid when the gizmo acts on every knot of a layer that may be placed (the reference image is
/// the fixed placement frame, so its motions always go to the knots).
fn route(layer: &LayerChannelSummary, field: &BSplineDisplacementV1, knots: &BTreeSet<(usize, usize)>) -> Routing {
    let movable = layer.layer_id != 0 && layer.instance_id != "primary";
    if movable && !knots.is_empty() && knots.len() == field.nx() * field.ny() {
        Routing::Rigid
    } else {
        Routing::Knots
    }
}

/// Routing of the active layer's gizmo (reactive), `None` without a selection.
pub(in crate::app) fn routing(session: Session, editor: DeformationEditor) -> Option<Routing> {
    let wanted = editor.target.get();
    let layer = session
        .resources
        .workspace()
        .layers
        .with(|layers| editable_layer(layers, wanted.as_deref()).cloned())?;
    let field = layer.deformation.as_ref()?.field.clone();
    let knots = effective_selection(editor, &field, selected_for(editor, &layer.instance_id), true);
    (!knots.is_empty()).then(|| route(&layer, &field, &knots))
}

/// World rotation (quaternion xyzw) by `angle` in a pane's (h, v) world plane, i.e. about the
/// axis `e_h x e_v`.
pub(super) fn plane_rotation(plane_axes: (usize, usize, usize), angle: f64) -> [f64; 4] {
    let (h, v, c) = plane_axes;
    let sign = if matches!((h, v), (0, 1) | (1, 2) | (2, 0)) { 1.0 } else { -1.0 };
    let half = 0.5 * angle;
    let mut q = [0.0, 0.0, 0.0, half.cos()];
    q[c] = sign * half.sin();
    q
}

/// The layer the selection tools act on, with its reference layer and field.
struct Target {
    layer: LayerChannelSummary,
    reference: LayerChannelSummary,
    field: BSplineDisplacementV1,
    axes: [usize; 2],
}

fn target(session: Session, editor: DeformationEditor) -> Option<Target> {
    let layers = session.resources.workspace().layers.get_untracked();
    let wanted = editor.target.get_untracked();
    let layer = editable_layer(&layers, wanted.as_deref())?.clone();
    let reference = reference_layer(&layers)?.clone();
    let field = layer.deformation.as_ref()?.field.clone();
    let axes = field.axis_indices().ok()?;
    Some(Target { layer, reference, field, axes })
}

/// Whether knot `[j, i, k]` is in a selection of `(i, j)` pairs (two-axis selections).
pub(super) fn is_selected(selected: &BTreeSet<(usize, usize)>, knot: [usize; 3]) -> bool {
    knot[2] == 0 && selected.contains(&(knot[1], knot[0]))
}

/// Selected knots of `instance` (reactive).
pub(super) fn selected_for(editor: DeformationEditor, instance: &str) -> BTreeSet<(usize, usize)> {
    editor
        .selection
        .get()
        .filter(|(owner, _)| owner == instance)
        .map(|(_, knots)| knots)
        .unwrap_or_default()
}

fn selected_untracked(editor: DeformationEditor, instance: &str) -> BTreeSet<(usize, usize)> {
    editor
        .selection
        .get_untracked()
        .filter(|(owner, _)| owner == instance)
        .map(|(_, knots)| knots)
        .unwrap_or_default()
}

fn store_selection(editor: DeformationEditor, instance: &str, knots: BTreeSet<(usize, usize)>) {
    editor.pivot.set(None);
    editor.limited.set(None);
    editor
        .selection
        .set((!knots.is_empty()).then(|| (instance.to_owned(), knots)));
}

/// Gizmo pivot: the user-placed pivot, else the centroid of the selected knots as displayed.
fn pivot(
    field: &BSplineDisplacementV1,
    custom: Option<(String, [f64; 2])>,
    instance: &str,
    selected: &BTreeSet<(usize, usize)>,
) -> Option<[f64; 2]> {
    if let Some((owner, point)) = custom {
        if owner == instance {
            return Some(point);
        }
    }
    if selected.is_empty() {
        return None;
    }
    let mut sum = [0.0; 2];
    for &(i, j) in selected {
        let shown = displayed_position(field, field.knot_position(i, j));
        sum[0] += shown[0];
        sum[1] += shown[1];
    }
    let n = selected.len() as f64;
    Some([sum[0] / n, sum[1] / n])
}

/// Start a selection or gizmo gesture. `None` = not handled here (single-knot editing may take
/// it); `Some(true)` = consumed.
pub(super) fn begin(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    viewport: PlaneViewport,
    at: [f64; 2],
    pointer_id: i32,
    modifiers: KnotModifiers,
) -> Option<bool> {
    let target = target(session, editor)?;
    pane_field_axes(&target.field, plane)?;
    let instance = target.layer.instance_id.clone();
    let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
    let selected = effective_selection(editor, &target.field, selected_untracked(editor, &instance), false);
    if let Some(pivot) = pivot(&target.field, editor.pivot.get_untracked(), &instance, &selected) {
        let pivot_pane = frame.pane_point(target.axes, pivot);
        let pixel = viewport.isotropic_pixel_radius(1.0).max(1e-12);
        let distance = (at[0] - pivot_pane[0]).hypot(at[1] - pivot_pane[1]) / pixel;
        let kind = if distance <= GIZMO_CENTRE_PX {
            Some(if modifiers.alt { GizmoKind::Pivot } else { GizmoKind::Translate })
        } else if (distance - GIZMO_RING_PX).abs() <= GIZMO_RING_TOLERANCE_PX {
            Some(GizmoKind::Rotate)
        } else {
            None
        };
        if let Some(kind) = kind.filter(|kind| *kind != GizmoKind::Pivot) {
            if route(&target.layer, &target.field, &selected) == Routing::Rigid {
                let start_pose = target.layer.canonical_placement();
                editor.limited.set(None);
                editor.gesture.set_value(Some(Gesture::Rigid {
                    pointer_id,
                    plane,
                    layer_id: target.layer.layer_id,
                    rotate: kind == GizmoKind::Rotate,
                    start_field: target.field.clone(),
                    start_pose,
                    pivot_world: frame.world(pivot_pane),
                    grab_world: frame.world(at),
                    last_pose: start_pose,
                    moved: false,
                }));
                return Some(true);
            }
        }
        if let Some(kind) = kind {
            let knots: Vec<(usize, usize)> = selected.iter().copied().collect();
            let displayed = knots
                .iter()
                .map(|&(i, j)| displayed_position(&target.field, target.field.knot_position(i, j)))
                .collect();
            editor.limited.set(None);
            editor.gesture.set_value(Some(Gesture::Gizmo {
                pointer_id,
                plane,
                layer_id: target.layer.layer_id,
                instance,
                kind,
                start: target.field.clone(),
                knots,
                displayed,
                pivot,
                grab: frame.field_point(target.axes, at),
                moved: false,
            }));
            return Some(true);
        }
    }
    if !editor.select_mode.get_untracked() {
        return None;
    }
    let click = hit_knot(session, plane, viewport, at).map(|(_, i, j)| (i, j));
    editor.rect.set(Some((plane, [at[0], at[1], at[0], at[1]])));
    editor.gesture.set_value(Some(Gesture::Rect {
        pointer_id,
        plane,
        instance,
        start: at,
        add: modifiers.add,
        toggle: modifiers.toggle,
        click,
        hits: BTreeSet::new(),
        moved: false,
    }));
    Some(true)
}

/// Continue a selection or gizmo gesture. Returns true if the event belonged to one.
pub(super) fn drag(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    viewport: Option<PlaneViewport>,
    at: [f64; 2],
    pointer_id: i32,
) -> bool {
    let Some(mut gesture) = editor.gesture.get_value() else {
        return false;
    };
    let Some(viewport) = viewport else {
        return true;
    };
    match &mut gesture {
        Gesture::Rect { pointer_id: owner, plane: rect_plane, start, hits, moved, .. } => {
            if *owner != pointer_id || *rect_plane != plane {
                return true;
            }
            let rect = [
                start[0].min(at[0]),
                start[1].min(at[1]),
                start[0].max(at[0]),
                start[1].max(at[1]),
            ];
            let pixel = viewport.isotropic_pixel_radius(1.0);
            *moved |= (rect[2] - rect[0]).max(rect[3] - rect[1]) > 3.0 * pixel;
            editor.rect.set(Some((plane, rect)));
            if let Some(target) = target(session, editor) {
                if let Some((glyphs, _)) = glyphs(
                    &target.layer,
                    &target.reference,
                    plane,
                    viewport.cut,
                    viewport.unclipped_bounds(),
                ) {
                    *hits = glyphs
                        .iter()
                        .filter(|glyph| {
                            (rect[0]..=rect[2]).contains(&glyph.handle[0])
                                && (rect[1]..=rect[3]).contains(&glyph.handle[1])
                        })
                        .map(|glyph| (glyph.i, glyph.j))
                        .collect();
                }
            }
        }
        Gesture::Gizmo {
            pointer_id: owner,
            plane: gizmo_plane,
            layer_id,
            instance,
            kind,
            start,
            knots,
            displayed,
            pivot,
            grab,
            moved,
        } => {
            if *owner != pointer_id || *gizmo_plane != plane {
                return true;
            }
            let Some(target) = target(session, editor) else {
                return true;
            };
            let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
            let now = frame.field_point(target.axes, at);
            let motion = match kind {
                GizmoKind::Pivot => {
                    editor.pivot.set(Some((
                        instance.clone(),
                        [pivot[0] + now[0] - grab[0], pivot[1] + now[1] - grab[1]],
                    )));
                    *moved = true;
                    editor.gesture.set_value(Some(gesture));
                    return true;
                }
                GizmoKind::Translate => KnotMotion {
                    translate: [now[0] - grab[0], now[1] - grab[1]],
                    angle: 0.0,
                    pivot: *pivot,
                },
                GizmoKind::Rotate => KnotMotion {
                    translate: [0.0, 0.0],
                    angle: (now[1] - pivot[1]).atan2(now[0] - pivot[0])
                        - (grab[1] - pivot[1]).atan2(grab[0] - pivot[0]),
                    pivot: *pivot,
                },
            };
            let (field, fraction) = move_knots_fold_safe(start, knots, displayed, motion);
            let limited = (fraction < 1.0 - 1e-9).then_some(fraction);
            if editor.limited.get_untracked() != limited {
                editor.limited.set(limited);
            }
            *moved = true;
            apply_local(session, editor, *layer_id, field);
        }
        Gesture::Rigid {
            pointer_id: owner,
            plane: gizmo_plane,
            layer_id,
            rotate,
            start_pose,
            pivot_world,
            grab_world,
            last_pose,
            moved,
            ..
        } => {
            if *owner != pointer_id || *gizmo_plane != plane {
                return true;
            }
            let Some(target) = target(session, editor) else {
                return true;
            };
            // World coordinates do not depend on the moving layer's placement.
            let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
            let now = frame.world(at);
            let pose = if *rotate {
                let (h, v, _) = plane.axes();
                let angle = (now[v] - pivot_world[v]).atan2(now[h] - pivot_world[h])
                    - (grab_world[v] - pivot_world[v]).atan2(grab_world[h] - pivot_world[h]);
                start_pose.rotate_about(plane_rotation(plane.axes(), angle), *pivot_world)
            } else {
                RigidPlacement::new(
                    [0.0, 0.0, 0.0, 1.0],
                    std::array::from_fn(|d| now[d] - grab_world[d]),
                )
                .and_then(|delta| start_pose.then(delta))
            };
            if let Ok(pose) = pose {
                if pose != *last_pose {
                    *last_pose = pose;
                    *moved = true;
                    // Live preview through the coalescing scene mutation queue.
                    session.set_image_placement(*layer_id, pose, false);
                }
            }
        }
    }
    editor.gesture.set_value(Some(gesture));
    true
}

/// Finish a selection or gizmo gesture. Returns true if the event belonged to one.
pub(super) fn end(session: Session, editor: DeformationEditor, pointer_id: i32) -> bool {
    let Some(gesture) = editor.gesture.get_value() else {
        return false;
    };
    match gesture {
        Gesture::Rect { pointer_id: owner, instance, add, toggle, click, hits, moved, .. } => {
            if owner != pointer_id {
                return true;
            }
            editor.gesture.set_value(None);
            editor.rect.set(None);
            let region: BTreeSet<(usize, usize)> = if moved {
                hits
            } else {
                click.into_iter().collect()
            };
            let mut knots = if add || toggle {
                selected_untracked(editor, &instance)
            } else {
                BTreeSet::new()
            };
            for knot in region {
                if toggle && knots.contains(&knot) {
                    knots.remove(&knot);
                } else {
                    knots.insert(knot);
                }
            }
            store_selection(editor, &instance, knots);
        }
        Gesture::Rigid { pointer_id: owner, layer_id, rotate, start_field, start_pose, last_pose, moved, .. } => {
            if owner != pointer_id {
                return true;
            }
            editor.gesture.set_value(None);
            if moved {
                push_snapshot(session, editor, layer_id, Snapshot { field: start_field.clone(), placement: start_pose });
                let reason = if rotate { "rotate layer" } else { "move layer" };
                commit_with_placement(session, editor, layer_id, start_field, last_pose, reason);
            }
        }
        Gesture::Gizmo { pointer_id: owner, layer_id, kind, start, moved, .. } => {
            if owner != pointer_id {
                return true;
            }
            editor.gesture.set_value(None);
            if kind == GizmoKind::Pivot || !moved {
                return true;
            }
            let current = session
                .resources
                .workspace()
                .layers
                .get_untracked()
                .iter()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| layer.deformation.as_ref())
                .map(|deformation| deformation.field.clone());
            if let Some(field) = current {
                push_undo(session, editor, layer_id, start);
                let reason = if kind == GizmoKind::Rotate { "rotate knots" } else { "move knots" };
                commit(session, editor, layer_id, Some(field), reason);
            }
        }
    }
    true
}

/// Abandon a gesture (pointer cancel or Escape): a gizmo restores the grid it started from.
pub(super) fn cancel(session: Session, editor: DeformationEditor) -> bool {
    let Some(gesture) = editor.gesture.get_value() else {
        return false;
    };
    editor.gesture.set_value(None);
    editor.rect.set(None);
    match gesture {
        Gesture::Gizmo { layer_id, start, moved: true, kind, .. } => {
            if kind != GizmoKind::Pivot {
                apply_local(session, editor, layer_id, start);
            }
            editor.limited.set(None);
        }
        Gesture::Rigid { layer_id, start_pose, moved: true, .. } => {
            session.set_image_placement(layer_id, start_pose, false);
        }
        _ => {}
    }
    true
}

/// Escape cancels a running gesture, else clears the knot selection.
pub(super) fn install_escape(editor: DeformationEditor) {
    let session = use_context::<Session>();
    let handle = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.key() != "Escape" {
            return;
        }
        let cancelled = session.is_some_and(|session| cancel(session, editor));
        if !cancelled && editor.selection.get_untracked().is_some() {
            editor.selection.set(None);
            editor.pivot.set(None);
            editor.limited.set(None);
        }
    });
    on_cleanup(move || handle.remove());
}

/// Edit the selection of the active layer from the ribbon.
pub(in crate::app) fn set_selection(session: Session, edit: SelectionEdit) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(target) = target(session, editor) else {
        return;
    };
    let (ny, nx) = (target.field.ny(), target.field.nx());
    let current = selected_untracked(editor, &target.layer.instance_id);
    let all = (0..ny).flat_map(|i| (0..nx).map(move |j| (i, j)));
    let neighbours = |(i, j): (usize, usize)| {
        let (i, j) = (i as i64, j as i64);
        (-1..=1).flat_map(move |di| (-1..=1).map(move |dj| (i + di, j + dj)))
    };
    let inside = |(i, j): (i64, i64)| (0..ny as i64).contains(&i) && (0..nx as i64).contains(&j);
    let knots: BTreeSet<(usize, usize)> = match edit {
        SelectionEdit::All => all.collect(),
        SelectionEdit::None => BTreeSet::new(),
        SelectionEdit::Invert => all.filter(|knot| !current.contains(knot)).collect(),
        SelectionEdit::Grow => all
            .filter(|&knot| {
                neighbours(knot)
                    .any(|(i, j)| inside((i, j)) && current.contains(&(i as usize, j as usize)))
            })
            .collect(),
        SelectionEdit::Shrink => current
            .iter()
            .copied()
            .filter(|&knot| {
                neighbours(knot)
                    .all(|(i, j)| inside((i, j)) && current.contains(&(i as usize, j as usize)))
            })
            .collect(),
    };
    store_selection(editor, &target.layer.instance_id, knots);
}

/// Number of selected knots of the active layer (reactive).
pub(in crate::app) fn selection_count(session: Session, editor: DeformationEditor) -> usize {
    let wanted = editor.target.get();
    let instance = session
        .resources
        .workspace()
        .layers
        .with(|layers| editable_layer(layers, wanted.as_deref()).map(|layer| layer.instance_id.clone()));
    instance.map_or(0, |instance| selected_for(editor, &instance).len())
}

/// Fraction of the latest gizmo motion that the fold limit allowed, if it was limited.
pub(in crate::app) fn selection_limited(editor: DeformationEditor) -> Option<f64> {
    editor.limited.get()
}

pub(in crate::app) fn reset_pivot(editor: DeformationEditor) {
    editor.pivot.set(None);
}

/// Move or rotate the selection by typed amounts (field units; degrees counter-clockwise from
/// the field's first axis towards its second) and commit it as one edit.
pub(in crate::app) fn apply_numeric_motion(session: Session, translate: [f64; 2], angle_degrees: f64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(target) = target(session, editor) else {
        return;
    };
    let instance = target.layer.instance_id.clone();
    let selected = effective_selection(editor, &target.field, selected_untracked(editor, &instance), false);
    let Some(pivot) = pivot(&target.field, editor.pivot.get_untracked(), &instance, &selected) else {
        session.fail("Select knots first");
        return;
    };
    if route(&target.layer, &target.field, &selected) == Routing::Rigid {
        // World motion: translation along the world axes that carry the field's axes, rotation
        // about the world axis normal to them, through the pivot as currently displayed.
        let [a, b] = target.axes;
        let Some(c) = (0..3).find(|axis| *axis != a && *axis != b) else {
            return;
        };
        let start_pose = target.layer.canonical_placement();
        let scale = target.layer.transform.scale;
        let mut local = [0.0; 3];
        local[a] = pivot[0] + 0.5 * scale[a];
        local[b] = pivot[1] + 0.5 * scale[b];
        let pivot_world = target.layer.transform.placement.transform_point(local);
        let mut delta = [0.0; 3];
        delta[a] = translate[0];
        delta[b] = translate[1];
        let pose = start_pose
            .rotate_about(plane_rotation((a, b, c), angle_degrees.to_radians()), pivot_world)
            .and_then(|pose| pose.then(RigidPlacement::new([0.0, 0.0, 0.0, 1.0], delta)?));
        match pose {
            Ok(pose) => {
                let layer_id = target.layer.layer_id;
                push_snapshot(session, editor, layer_id, Snapshot { field: target.field.clone(), placement: start_pose });
                let reason = if angle_degrees != 0.0 { "rotate layer" } else { "move layer" };
                commit_with_placement(session, editor, layer_id, target.field, pose, reason);
            }
            Err(error) => session.fail(error),
        }
        return;
    }
    let knots: Vec<(usize, usize)> = selected.into_iter().collect();
    let displayed: Vec<[f64; 2]> = knots
        .iter()
        .map(|&(i, j)| displayed_position(&target.field, target.field.knot_position(i, j)))
        .collect();
    let motion = KnotMotion { translate, angle: angle_degrees.to_radians(), pivot };
    let (field, fraction) = move_knots_fold_safe(&target.field, &knots, &displayed, motion);
    editor
        .limited
        .set((fraction < 1.0 - 1e-9).then_some(fraction));
    let layer_id = target.layer.layer_id;
    push_undo(session, editor, layer_id, target.field);
    apply_local(session, editor, layer_id, field.clone());
    let reason = if angle_degrees != 0.0 { "rotate knots" } else { "move knots" };
    commit(session, editor, layer_id, Some(field), reason);
}

/// Selection rectangle and gizmo for one pane's knot overlay (SVG, pane coordinates).
pub(super) fn overlay_extras(
    editor: DeformationEditor,
    layer: &LayerChannelSummary,
    reference: &LayerChannelSummary,
    plane: Plane,
    cut: u32,
    pixel: f64,
) -> AnyView {
    let rect = editor
        .rect
        .get()
        .filter(|(rect_plane, _)| *rect_plane == plane)
        .map(|(_, rect)| {
            view! {
                <rect class="deformation-select-rect" x=rect[0] y=rect[1]
                    width=rect[2] - rect[0] height=rect[3] - rect[1]
                    fill="rgba(255,213,74,0.08)" stroke="#ffd54a" stroke-width=1.0 * pixel
                    stroke-dasharray=format!("{} {}", 4.0 * pixel, 3.0 * pixel)/>
            }
        });
    let gizmo = layer.deformation.as_ref().and_then(|deformation| {
        let field = &deformation.field;
        pane_field_axes(field, plane)?;
        let axes = field.axis_indices().ok()?;
        let selected = effective_selection(editor, field, selected_for(editor, &layer.instance_id), true);
        let centre = pivot(field, editor.pivot.get(), &layer.instance_id, &selected)?;
        let rigid = route(layer, field, &selected) == Routing::Rigid;
        let frame = LayerFrame::new(layer, reference, plane, cut);
        let [x, y] = frame.pane_point(axes, centre);
        let arm = GIZMO_CENTRE_PX * pixel;
        let ring = GIZMO_RING_PX * pixel;
        let limited = editor.limited.get().is_some();
        let colour = if limited { "#e8a33d" } else if rigid { "#7fd4ff" } else { "#ffd54a" };
        Some(view! {
            <g class="deformation-gizmo" class:limited=limited class:rigid=rigid>
                <circle class="deformation-gizmo-ring" cx=x cy=y r=ring fill="none" stroke=colour
                    stroke-opacity="0.85" stroke-width=2.0 * pixel/>
                <circle cx=x + ring cy=y r=3.5 * pixel fill=colour/>
                <line x1=x - arm y1=y x2=x + arm y2=y stroke=colour stroke-width=2.0 * pixel/>
                <line x1=x y1=y - arm x2=x y2=y + arm stroke=colour stroke-width=2.0 * pixel/>
                <circle class="deformation-gizmo-centre" cx=x cy=y r=3.0 * pixel fill="none" stroke=colour
                    stroke-width=1.5 * pixel/>
            </g>
        })
    });
    view! { {rect} {gizmo} }.into_any()
}
