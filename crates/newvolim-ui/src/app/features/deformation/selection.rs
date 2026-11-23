//! Knot selection and editing in the 2D panes, for fields with two or three axes.
//!
//! One edit mode ("Edit knots"): click a knot to select it (Shift adds, Ctrl or Cmd toggles),
//! drag a knot to move the selection (it is selected first if it was not), drag on empty space
//! to draw a selection rectangle, drag the gizmo centre to move, its ring to rotate, Alt-drag the
//! centre to move the pivot. A selects all, Alt+A or Esc selects none; G and R start a move or
//! rotation that follows the pointer until a click (Esc cancels). A pane edits the knots of the
//! layer it shows (the knot layer nearest the cut along the pane normal for three-axis fields).
//!
//! Every motion solves the coefficients of the moved knots (the selection plus, with proportional
//! editing, unselected knots within the falloff radius, weighted) so each knot's tissue lands on
//! its target; the whole motion is scaled back at the fold limit. Moving every knot routes to the
//! layer's rigid placement instead (exact at any angle).

use crate::app::features::deformation::{
    apply_local, commit, commit_with_placement, editable_layer, glyphs, push_snapshot, push_undo,
    reference_layer, DeformationEditor, LayerFrame, Snapshot,
};
use crate::app::application::session::Session;
use crate::app::services::plane_viewport::PlaneViewport;
use crate::plane_warp::{displayed_position3, move_knots_fold_safe3, proportional_weights, KnotMotion3};
use leptos::prelude::*;
use newvolim_protocol::{
    BSplineDisplacementV1, KnotIndex, LayerChannelSummary, OrthogonalPlane as Plane, RigidPlacement,
};
use std::collections::BTreeSet;

/// Gizmo geometry in screen pixels.
const GIZMO_RING_PX: f64 = 38.0;
const GIZMO_CENTRE_PX: f64 = 10.0;
const GIZMO_RING_TOLERANCE_PX: f64 = 7.0;
const KNOT_HIT_PX: f64 = 9.0;

/// Pointer modifiers: `add` (Shift), `toggle` (Ctrl or Cmd), `alt` (move the pivot).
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
    /// Extend the selection along the given scene axis through every knot layer ("all z").
    AllLayers(usize),
}

/// Where a motion goes: the knots of the field, or the layer's rigid placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum Routing {
    Knots,
    Rigid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MotionKind {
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
        hits: BTreeSet<KnotIndex>,
    },
    /// Move, rotate or pivot gesture on the knots. `pointer_id` is `None` for a modal G/R
    /// gesture, which follows the pointer without a button until a click.
    Knots {
        pointer_id: Option<i32>,
        plane: Plane,
        layer_id: u64,
        instance: String,
        kind: MotionKind,
        start: BSplineDisplacementV1,
        knots: Vec<(KnotIndex, f64)>,
        displayed: Vec<[f64; 3]>,
        pivot: [f64; 3],
        /// Pointer at the start, along the field axes.
        grab: [f64; 3],
        /// Field-axis indices of the pane's horizontal and vertical axes.
        slots: (usize, usize),
        moved: bool,
    },
    /// A motion of every knot, routed to the rigid placement.
    Rigid {
        pointer_id: Option<i32>,
        plane: Plane,
        layer_id: u64,
        rotate: bool,
        start_field: BSplineDisplacementV1,
        start_pose: RigidPlacement,
        pivot_world: [f64; 3],
        grab_world: [f64; 3],
        last_pose: RigidPlacement,
        moved: bool,
    },
}

/// The layer the tools act on, its reference layer and field.
struct Target {
    layer: LayerChannelSummary,
    reference: LayerChannelSummary,
    field: BSplineDisplacementV1,
    axes: Vec<usize>,
}

fn target(session: Session, editor: DeformationEditor) -> Option<Target> {
    let layers = session.resources.workspace().layers.get_untracked();
    let wanted = editor.target.get_untracked();
    let layer = editable_layer(&layers, wanted.as_deref())?.clone();
    let reference = reference_layer(&layers)?.clone();
    let field = layer.deformation.as_ref()?.field.clone();
    let axes = field.field_axes().ok()?;
    Some(Target { layer, reference, field, axes })
}

/// Field-axis indices of a pane's two axes, if both are field axes.
fn pane_slots(axes: &[usize], plane: Plane) -> Option<(usize, usize)> {
    let (h, v, _) = plane.axes();
    Some((axes.iter().position(|a| *a == h)?, axes.iter().position(|a| *a == v)?))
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

/// Rigid when the motion acts on every knot of a layer that may be placed (the reference image is
/// the fixed placement frame, so its motions always go to the knots).
pub(super) fn route(layer: &LayerChannelSummary, field: &BSplineDisplacementV1, knots: &BTreeSet<KnotIndex>) -> Routing {
    let movable = layer.layer_id != 0 && layer.instance_id != "primary";
    let total: usize = field.counts().iter().product();
    if movable && !knots.is_empty() && knots.len() == total {
        Routing::Rigid
    } else {
        Routing::Knots
    }
}

/// Routing of the active layer's selection (reactive), `None` without a selection.
pub(in crate::app) fn routing(session: Session, editor: DeformationEditor) -> Option<Routing> {
    let wanted = editor.target.get();
    let layer = session
        .resources
        .workspace()
        .layers
        .with(|layers| editable_layer(layers, wanted.as_deref()).cloned())?;
    let field = layer.deformation.as_ref()?.field.clone();
    let knots = selected_for(editor, &layer.instance_id);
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

/// Whether knot `[j, i, k]` is selected.
pub(super) fn is_selected(selected: &BTreeSet<KnotIndex>, knot: KnotIndex) -> bool {
    selected.contains(&knot)
}

/// Selected knots of `instance` (reactive).
pub(super) fn selected_for(editor: DeformationEditor, instance: &str) -> BTreeSet<KnotIndex> {
    editor
        .selection
        .get()
        .filter(|(owner, _)| owner == instance)
        .map(|(_, knots)| knots)
        .unwrap_or_default()
}

pub(super) fn selected_untracked(editor: DeformationEditor, instance: &str) -> BTreeSet<KnotIndex> {
    editor
        .selection
        .get_untracked()
        .filter(|(owner, _)| owner == instance)
        .map(|(_, knots)| knots)
        .unwrap_or_default()
}

pub(super) fn store_selection(editor: DeformationEditor, instance: &str, knots: BTreeSet<KnotIndex>) {
    editor.pivot.set(None);
    editor.limited.set(None);
    editor
        .selection
        .set((!knots.is_empty()).then(|| (instance.to_owned(), knots)));
}

/// Gizmo pivot along the field axes: the user-placed pivot, else the centroid of the selected
/// knots as displayed.
fn pivot(
    field: &BSplineDisplacementV1,
    custom: Option<(String, [f64; 3])>,
    instance: &str,
    selected: &BTreeSet<KnotIndex>,
) -> Option<[f64; 3]> {
    if let Some((owner, point)) = custom {
        if owner == instance {
            return Some(point);
        }
    }
    if selected.is_empty() {
        return None;
    }
    let mut sum = [0.0; 3];
    for knot in selected {
        let shown = displayed_position3(field, field.knot_position3(*knot));
        for c in 0..3 {
            sum[c] += shown[c];
        }
    }
    let n = selected.len() as f64;
    Some(sum.map(|value| value / n))
}

/// Knot under the pointer in this pane (within a few pixels of its handle).
fn hit(target: &Target, plane: Plane, viewport: PlaneViewport, at: [f64; 2]) -> Option<KnotIndex> {
    let (glyphs, _) = glyphs(&target.layer, &target.reference, plane, viewport.cut, viewport.unclipped_bounds())?;
    let radius = viewport.isotropic_pixel_radius(KNOT_HIT_PX);
    glyphs
        .into_iter()
        .map(|glyph| ((glyph.handle[0] - at[0]).hypot(glyph.handle[1] - at[1]), [glyph.j, glyph.i, glyph.k]))
        .filter(|(distance, _)| *distance <= radius)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, knot)| knot)
}

/// Start a gesture on the selection (the knots, or the rigid placement when every knot moves).
#[allow(clippy::too_many_arguments)]
fn start_motion(
    editor: DeformationEditor,
    target: &Target,
    plane: Plane,
    viewport: PlaneViewport,
    at: [f64; 2],
    pointer_id: Option<i32>,
    kind: MotionKind,
    selected: &BTreeSet<KnotIndex>,
) -> Option<()> {
    let slots = pane_slots(&target.axes, plane)?;
    let instance = target.layer.instance_id.clone();
    let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
    let centre = pivot(&target.field, editor.pivot.get_untracked(), &instance, selected)?;
    editor.limited.set(None);
    if kind != MotionKind::Pivot && route(&target.layer, &target.field, selected) == Routing::Rigid {
        let start_pose = target.layer.canonical_placement();
        editor.gesture.set_value(Some(Gesture::Rigid {
            pointer_id,
            plane,
            layer_id: target.layer.layer_id,
            rotate: kind == MotionKind::Rotate,
            start_field: target.field.clone(),
            start_pose,
            pivot_world: frame.world(pane_point(frame, &target.axes, centre)),
            grab_world: frame.world(at),
            last_pose: start_pose,
            moved: false,
        }));
        return Some(());
    }
    let selection: Vec<KnotIndex> = selected.iter().copied().collect();
    let knots = proportional_weights(&target.field, &selection, editor.falloff.get_untracked());
    let displayed = knots
        .iter()
        .map(|(knot, _)| displayed_position3(&target.field, target.field.knot_position3(*knot)))
        .collect();
    editor.gesture.set_value(Some(Gesture::Knots {
        pointer_id,
        plane,
        layer_id: target.layer.layer_id,
        instance,
        kind,
        start: target.field.clone(),
        knots,
        displayed,
        pivot: centre,
        grab: field_point(frame, &target.axes, at),
        slots,
        moved: false,
    }));
    Some(())
}

/// Start a pointer gesture. `None` = not handled (no editable field in this pane).
pub(super) fn begin(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    viewport: PlaneViewport,
    at: [f64; 2],
    pointer_id: i32,
    modifiers: KnotModifiers,
) -> Option<bool> {
    // A click confirms a modal G/R gesture.
    if editor.gesture.with_value(|gesture| {
        matches!(gesture, Some(Gesture::Knots { pointer_id: None, .. } | Gesture::Rigid { pointer_id: None, .. }))
    }) {
        finish(session, editor);
        return Some(true);
    }
    let target = target(session, editor)?;
    pane_slots(&target.axes, plane)?;
    let instance = target.layer.instance_id.clone();
    let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
    let selected = selected_untracked(editor, &instance);
    if let Some(centre) = pivot(&target.field, editor.pivot.get_untracked(), &instance, &selected) {
        let pivot_pane = pane_point(frame, &target.axes, centre);
        let pixel = viewport.isotropic_pixel_radius(1.0).max(1e-12);
        let distance = (at[0] - pivot_pane[0]).hypot(at[1] - pivot_pane[1]) / pixel;
        let kind = if distance <= GIZMO_CENTRE_PX {
            Some(if modifiers.alt { MotionKind::Pivot } else { MotionKind::Translate })
        } else if (distance - GIZMO_RING_PX).abs() <= GIZMO_RING_TOLERANCE_PX {
            Some(MotionKind::Rotate)
        } else {
            None
        };
        if let Some(kind) = kind {
            start_motion(editor, &target, plane, viewport, at, Some(pointer_id), kind, &selected)?;
            return Some(true);
        }
    }
    if let Some(knot) = hit(&target, plane, viewport, at) {
        if modifiers.add || modifiers.toggle {
            let mut knots = selected;
            if modifiers.toggle && knots.contains(&knot) {
                knots.remove(&knot);
            } else {
                knots.insert(knot);
            }
            store_selection(editor, &instance, knots);
            return Some(true);
        }
        let knots = if selected.contains(&knot) {
            selected
        } else {
            let knots: BTreeSet<KnotIndex> = std::iter::once(knot).collect();
            store_selection(editor, &instance, knots.clone());
            knots
        };
        start_motion(editor, &target, plane, viewport, at, Some(pointer_id), MotionKind::Translate, &knots)?;
        return Some(true);
    }
    editor.rect.set(Some((plane, [at[0], at[1], at[0], at[1]])));
    editor.gesture.set_value(Some(Gesture::Rect {
        pointer_id,
        plane,
        instance,
        start: at,
        add: modifiers.add,
        toggle: modifiers.toggle,
        hits: BTreeSet::new(),
    }));
    Some(true)
}

/// Continue a gesture (or, without one, remember the hover position for G/R). Returns true if
/// the event belonged to a gesture.
pub(super) fn drag(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    viewport: Option<PlaneViewport>,
    at: [f64; 2],
    pointer_id: i32,
) -> bool {
    let Some(viewport) = viewport else {
        return editor.gesture.with_value(Option::is_some);
    };
    editor.hover_at.set_value(Some((plane, at, viewport)));
    let Some(mut gesture) = editor.gesture.get_value() else {
        return false;
    };
    let owns = |owner: Option<i32>, gesture_plane: Plane| owner.is_none_or(|owner| owner == pointer_id) && gesture_plane == plane;
    match &mut gesture {
        Gesture::Rect { pointer_id: owner, plane: rect_plane, start, hits, .. } => {
            if *owner != pointer_id || *rect_plane != plane {
                return true;
            }
            let rect = [start[0].min(at[0]), start[1].min(at[1]), start[0].max(at[0]), start[1].max(at[1])];
            editor.rect.set(Some((plane, rect)));
            if let Some(target) = target(session, editor) {
                if let Some((glyphs, _)) =
                    glyphs(&target.layer, &target.reference, plane, viewport.cut, viewport.unclipped_bounds())
                {
                    *hits = glyphs
                        .iter()
                        .filter(|glyph| {
                            (rect[0]..=rect[2]).contains(&glyph.handle[0]) && (rect[1]..=rect[3]).contains(&glyph.handle[1])
                        })
                        .map(|glyph| [glyph.j, glyph.i, glyph.k])
                        .collect();
                }
            }
        }
        Gesture::Knots { pointer_id: owner, plane: gesture_plane, layer_id, instance, kind, start, knots, displayed, pivot, grab, slots, moved } => {
            if !owns(*owner, *gesture_plane) {
                return owner.is_some();
            }
            let Some(target) = target(session, editor) else {
                return true;
            };
            let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
            let now = field_point(frame, &target.axes, at);
            if *kind == MotionKind::Pivot {
                editor.pivot.set(Some((instance.clone(), std::array::from_fn(|c| pivot[c] + now[c] - grab[c]))));
                *moved = true;
                editor.gesture.set_value(Some(gesture));
                return true;
            }
            let (a, b) = *slots;
            let motion = match kind {
                MotionKind::Rotate => KnotMotion3 {
                    translate: [0.0; 3],
                    angle: (now[b] - pivot[b]).atan2(now[a] - pivot[a]) - (grab[b] - pivot[b]).atan2(grab[a] - pivot[a]),
                    plane: (a, b),
                    pivot: *pivot,
                },
                _ => {
                    let mut translate = [0.0; 3];
                    translate[a] = now[a] - grab[a];
                    translate[b] = now[b] - grab[b];
                    KnotMotion3 { translate, angle: 0.0, plane: (a, b), pivot: *pivot }
                }
            };
            let (field, fraction) = move_knots_fold_safe3(start, knots, displayed, motion);
            let limited = (fraction < 1.0 - 1e-9).then_some(fraction);
            if editor.limited.get_untracked() != limited {
                editor.limited.set(limited);
            }
            *moved = true;
            apply_local(session, editor, *layer_id, field);
        }
        Gesture::Rigid { pointer_id: owner, plane: gesture_plane, layer_id, rotate, start_pose, pivot_world, grab_world, last_pose, moved, .. } => {
            if !owns(*owner, *gesture_plane) {
                return owner.is_some();
            }
            let Some(target) = target(session, editor) else {
                return true;
            };
            let frame = LayerFrame::new(&target.layer, &target.reference, plane, viewport.cut);
            let now = frame.world(at);
            let pose = if *rotate {
                let (h, v, _) = plane.axes();
                let angle = (now[v] - pivot_world[v]).atan2(now[h] - pivot_world[h])
                    - (grab_world[v] - pivot_world[v]).atan2(grab_world[h] - pivot_world[h]);
                start_pose.rotate_about(plane_rotation(plane.axes(), angle), *pivot_world)
            } else {
                RigidPlacement::new([0.0, 0.0, 0.0, 1.0], std::array::from_fn(|d| now[d] - grab_world[d]))
                    .and_then(|delta| start_pose.then(delta))
            };
            if let Ok(pose) = pose {
                if pose != *last_pose {
                    *last_pose = pose;
                    *moved = true;
                    session.set_image_placement(*layer_id, pose, false);
                }
            }
        }
    }
    editor.gesture.set_value(Some(gesture));
    true
}

/// Commit a running motion gesture.
fn finish(session: Session, editor: DeformationEditor) {
    let Some(gesture) = editor.gesture.get_value() else {
        return;
    };
    editor.gesture.set_value(None);
    editor.rect.set(None);
    match gesture {
        Gesture::Rect { .. } => {}
        Gesture::Knots { layer_id, kind, start, moved, .. } => {
            if kind == MotionKind::Pivot || !moved {
                return;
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
                let reason = if kind == MotionKind::Rotate { "rotate knots" } else { "move knots" };
                commit(session, editor, layer_id, Some(field), reason);
            }
        }
        Gesture::Rigid { layer_id, rotate, start_field, start_pose, last_pose, moved, .. } => {
            if moved {
                push_snapshot(session, editor, layer_id, Snapshot { field: start_field.clone(), placement: start_pose });
                let reason = if rotate { "rotate layer" } else { "move layer" };
                commit_with_placement(session, editor, layer_id, start_field, last_pose, reason);
            }
        }
    }
}

/// Finish a pointer gesture. Returns true if the event belonged to one.
pub(super) fn end(session: Session, editor: DeformationEditor, pointer_id: i32) -> bool {
    let Some(gesture) = editor.gesture.get_value() else {
        return false;
    };
    match &gesture {
        Gesture::Rect { pointer_id: owner, instance, add, toggle, hits, .. } => {
            if *owner != pointer_id {
                return true;
            }
            editor.gesture.set_value(None);
            editor.rect.set(None);
            let mut knots = if *add || *toggle { selected_untracked(editor, instance) } else { BTreeSet::new() };
            for knot in hits {
                if *toggle && knots.contains(knot) {
                    knots.remove(knot);
                } else {
                    knots.insert(*knot);
                }
            }
            store_selection(editor, instance, knots);
        }
        Gesture::Knots { pointer_id: Some(owner), .. } | Gesture::Rigid { pointer_id: Some(owner), .. } => {
            if *owner != pointer_id {
                return true;
            }
            finish(session, editor);
        }
        // Modal gestures end with the next click (see `begin`).
        _ => {}
    }
    true
}

/// Abandon a gesture (pointer cancel or Esc), restoring its start state.
pub(super) fn cancel(session: Session, editor: DeformationEditor) -> bool {
    let Some(gesture) = editor.gesture.get_value() else {
        return false;
    };
    editor.gesture.set_value(None);
    editor.rect.set(None);
    match gesture {
        Gesture::Knots { layer_id, start, moved: true, kind, .. } => {
            if kind != MotionKind::Pivot {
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

/// Start a modal move (G) or rotation (R) at the last hover position.
fn start_modal(session: Session, editor: DeformationEditor, rotate: bool) {
    let Some((plane, at, viewport)) = editor.hover_at.get_value() else {
        return;
    };
    let Some(target) = target(session, editor) else {
        return;
    };
    let selected = selected_untracked(editor, &target.layer.instance_id);
    if selected.is_empty() {
        return;
    }
    let kind = if rotate { MotionKind::Rotate } else { MotionKind::Translate };
    let _ = start_motion(editor, &target, plane, viewport, at, None, kind, &selected);
}

/// Keyboard: Esc cancels a gesture, else clears the selection; A selects all, Alt+A none; G and
/// R start a modal move or rotation; all only while knot editing is on and focus is not in a
/// text field.
pub(super) fn install_keys(editor: DeformationEditor) {
    let session = use_context::<Session>();
    let handle = window_event_listener(leptos::ev::keydown, move |ev| {
        let Some(session) = session else {
            return;
        };
        if !editor.edit.get_untracked() {
            return;
        }
        // Only text entry keeps the keys; checkboxes, buttons and closed menus do not.
        let typing = ev
            .target()
            .and_then(|target| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(target).ok())
            .is_some_and(|element| match element.tag_name().as_str() {
                "TEXTAREA" => true,
                "INPUT" => !matches!(
                    element.get_attribute("type").unwrap_or_default().as_str(),
                    "checkbox" | "radio" | "button" | "range" | "color"
                ),
                _ => element.has_attribute("contenteditable"),
            });
        if typing {
            return;
        }
        match ev.key().as_str() {
            "Escape" => {
                if !cancel(session, editor) && editor.selection.get_untracked().is_some() {
                    edit_selection(session, editor, SelectionEdit::None);
                }
            }
            "a" | "A" if !ev.ctrl_key() && !ev.meta_key() => {
                ev.prevent_default();
                edit_selection(session, editor, if ev.alt_key() { SelectionEdit::None } else { SelectionEdit::All });
            }
            "g" | "G" if !ev.ctrl_key() && !ev.meta_key() && !ev.alt_key() => start_modal(session, editor, false),
            "r" | "R" if !ev.ctrl_key() && !ev.meta_key() && !ev.alt_key() => start_modal(session, editor, true),
            _ => {}
        }
    });
    on_cleanup(move || handle.remove());
}

/// Edit the selection of the active layer from the ribbon or the keyboard.
pub(in crate::app) fn set_selection(session: Session, edit: SelectionEdit) {
    if let Some(editor) = use_context::<DeformationEditor>() {
        edit_selection(session, editor, edit);
    }
}

/// [`set_selection`] with an explicit editor (event listeners run outside the reactive owner,
/// where `use_context` finds nothing).
fn edit_selection(session: Session, editor: DeformationEditor, edit: SelectionEdit) {
    let Some(target) = target(session, editor) else {
        return;
    };
    let dims = target.field.dims();
    let counts = target.field.counts();
    let current = selected_untracked(editor, &target.layer.instance_id);
    let all = target.field.knots();
    let inside = |knot: [i64; 3]| (0..3).all(|d| (0..counts[d] as i64).contains(&knot[d]));
    let neighbours = |knot: KnotIndex| {
        let at = knot.map(|v| v as i64);
        let reach: [i64; 3] = std::array::from_fn(|d| if d < dims { 1 } else { 0 });
        let mut out = Vec::with_capacity(27);
        for dk in -reach[2]..=reach[2] {
            for di in -reach[1]..=reach[1] {
                for dj in -reach[0]..=reach[0] {
                    out.push([at[0] + dj, at[1] + di, at[2] + dk]);
                }
            }
        }
        out
    };
    let selected_at = |knot: [i64; 3]| inside(knot) && current.contains(&knot.map(|v| v as usize));
    let knots: BTreeSet<KnotIndex> = match edit {
        SelectionEdit::All => all.collect(),
        SelectionEdit::None => BTreeSet::new(),
        SelectionEdit::Invert => all.filter(|knot| !current.contains(knot)).collect(),
        SelectionEdit::Grow => all.filter(|knot| neighbours(*knot).into_iter().any(selected_at)).collect(),
        SelectionEdit::Shrink => current.iter().copied().filter(|knot| neighbours(*knot).into_iter().all(selected_at)).collect(),
        SelectionEdit::AllLayers(axis) => match target.axes.iter().position(|a| *a == axis) {
            Some(slot) => all
                .filter(|knot| current.iter().any(|c| (0..3).all(|d| d == slot || c[d] == knot[d])))
                .collect(),
            None => current,
        },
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

/// Whether the pivot was moved by the user (reactive).
pub(in crate::app) fn pivot_is_custom(editor: DeformationEditor) -> bool {
    editor.pivot.get().is_some()
}

pub(in crate::app) fn reset_pivot(editor: DeformationEditor) {
    editor.pivot.set(None);
}

/// Rotate the selection by `angle_degrees` (counter-clockwise in the last hovered pane, XY by
/// default) about the pivot and commit it as one edit.
pub(in crate::app) fn rotate_selection(session: Session, angle_degrees: f64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(target) = target(session, editor) else {
        return;
    };
    let instance = target.layer.instance_id.clone();
    let selected = selected_untracked(editor, &instance);
    let Some(centre) = pivot(&target.field, editor.pivot.get_untracked(), &instance, &selected) else {
        session.fail("Select knots first");
        return;
    };
    let plane = editor
        .hover_at
        .get_value()
        .map(|(plane, _, _)| plane)
        .filter(|plane| pane_slots(&target.axes, *plane).is_some())
        .unwrap_or(Plane::Xy);
    let Some(slots) = pane_slots(&target.axes, plane) else {
        return;
    };
    let layer_id = target.layer.layer_id;
    if route(&target.layer, &target.field, &selected) == Routing::Rigid {
        // Whole layer: rotate the placement about the pivot as displayed, about the pane normal.
        let start_pose = target.layer.canonical_placement();
        let scale = target.layer.transform.scale;
        let mut local = [0.0; 3];
        for (d, axis) in target.axes.iter().enumerate() {
            local[*axis] = centre[d] + 0.5 * scale[*axis];
        }
        let pivot_world = target.layer.transform.placement.transform_point(local);
        match start_pose.rotate_about(plane_rotation(plane.axes(), angle_degrees.to_radians()), pivot_world) {
            Ok(pose) => {
                push_snapshot(session, editor, layer_id, Snapshot { field: target.field.clone(), placement: start_pose });
                commit_with_placement(session, editor, layer_id, target.field, pose, "rotate layer");
            }
            Err(error) => session.fail(error),
        }
        return;
    }
    let selection: Vec<KnotIndex> = selected.into_iter().collect();
    let knots = proportional_weights(&target.field, &selection, editor.falloff.get_untracked());
    let displayed: Vec<[f64; 3]> = knots
        .iter()
        .map(|(knot, _)| displayed_position3(&target.field, target.field.knot_position3(*knot)))
        .collect();
    let motion = KnotMotion3 { translate: [0.0; 3], angle: angle_degrees.to_radians(), plane: slots, pivot: centre };
    let (field, fraction) = move_knots_fold_safe3(&target.field, &knots, &displayed, motion);
    editor.limited.set((fraction < 1.0 - 1e-9).then_some(fraction));
    push_undo(session, editor, layer_id, target.field);
    apply_local(session, editor, layer_id, field.clone());
    commit(session, editor, layer_id, Some(field), "rotate knots");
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
        let axes = field.field_axes().ok()?;
        pane_slots(&axes, plane)?;
        let selected = selected_for(editor, &layer.instance_id);
        let custom = editor.pivot.get();
        let is_custom = custom.as_ref().is_some_and(|(owner, _)| *owner == layer.instance_id);
        let centre = pivot(field, custom, &layer.instance_id, &selected)?;
        let frame = LayerFrame::new(layer, reference, plane, cut);
        let [x, y] = pane_point(frame, &axes, centre);
        let arm = GIZMO_CENTRE_PX * pixel;
        let ring = GIZMO_RING_PX * pixel;
        let limited = editor.limited.get().is_some();
        let rigid = route(layer, field, &selected) == Routing::Rigid;
        let colour = if limited { "#e8a33d" } else if rigid { "#7fd4ff" } else { "#ffd54a" };
        let pivot_title = if is_custom {
            "Rotation centre (moved). Alt-drag to move; Pivot: reset in the ribbon returns it to the selection centre."
        } else {
            "Rotation centre: the selection centre. Alt-drag to move it."
        };
        Some(view! {
            <g class="deformation-gizmo" class:limited=limited class:rigid=rigid>
                <circle class="deformation-gizmo-ring" cx=x cy=y r=ring fill="none" stroke=colour
                    stroke-opacity="0.85" stroke-width=2.0 * pixel>
                    <title>"Drag the ring to rotate the selection about the rotation centre"</title>
                </circle>
                <circle cx=x + ring cy=y r=3.5 * pixel fill=colour/>
                <line x1=x - arm y1=y x2=x + arm y2=y stroke=colour stroke-width=2.0 * pixel/>
                <line x1=x y1=y - arm x2=x y2=y + arm stroke=colour stroke-width=2.0 * pixel/>
                <circle class="deformation-gizmo-centre" cx=x cy=y r=3.0 * pixel fill="none" stroke=colour
                    stroke-width=1.5 * pixel>
                    <title>{pivot_title}</title>
                </circle>
            </g>
        })
    });
    view! { {rect} {gizmo} }.into_any()
}
