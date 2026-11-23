//! B-spline displaced image layers: knot display, drag editing, undo/reset and export.
//!
//! The control grid is authoritative on the server (`/layers/{layer}/deformation`). Dragging a
//! knot updates the workspace layer optimistically with a browser-local revision, so the
//! retained 2D renderer restyles its warped tiles with the new control texture on the next
//! frame; pointer-up commits the grid and adopts the server revision.

use crate::app::application::session::Session;
use crate::app::services::http_client::{post_route, put_route};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    BSplineDisplacementV1, LayerChannelSummary, LayerDeformation, BSPLINE_MAX_JACOBIAN_ENTRY,
    LayerDeformationEdit, LayerTransformValue, OrthogonalPlane as Plane,
};
use crate::plane_warp::{displayed_position, solve_knot_fold_safe};
use std::collections::HashMap;

const MAX_UNDO: usize = 128;
const MAX_DRAWN_KNOTS: usize = 4096;
/// Browser-local revisions live in a disjoint range from server revisions.
const LOCAL_REVISION_BASE: u64 = 1 << 62;

#[derive(Clone, Debug)]
struct KnotDrag {
    layer_id: u64,
    pointer_id: i32,
    i: usize,
    j: usize,
    start: BSplineDisplacementV1,
    /// Handle minus pointer at the start, in layer physical micrometres along the field axes.
    offset: [f64; 2],
    moved: bool,
}

/// UI state for every deformation-capable pane in one workspace.
#[derive(Clone, Copy)]
pub(in crate::app) struct DeformationEditor {
    show_knots: RwSignal<bool>,
    show_arrows: RwSignal<bool>,
    edit: RwSignal<bool>,
    /// |D| tint scale in micrometres; 0 disables the tint.
    tint_um: RwSignal<f32>,
    hovered: RwSignal<Option<(u64, usize, usize)>>,
    /// `(instance, i, j)` of a knot held at the fold limit by the latest drag.
    clamped: RwSignal<Option<(String, usize, usize)>>,
    /// Per-layer undo stacks keyed by [`undo_key`] (primary dataset and image instance), not
    /// by layer id: scene reinstalls renumber layer ids between an edit and its undo.
    undo: StoredValue<HashMap<String, Vec<BSplineDisplacementV1>>, LocalStorage>,
    drag: StoredValue<Option<KnotDrag>, LocalStorage>,
    local_revision: StoredValue<u64, LocalStorage>,
    commit_sequence: StoredValue<u64, LocalStorage>,
}

impl DeformationEditor {
    pub(in crate::app) fn new() -> Self {
        Self {
            show_knots: RwSignal::new(true),
            show_arrows: RwSignal::new(true),
            edit: RwSignal::new(false),
            tint_um: RwSignal::new(0.0),
            hovered: RwSignal::new(None),
            clamped: RwSignal::new(None),
            undo: StoredValue::new_local(HashMap::new()),
            drag: StoredValue::new_local(None),
            local_revision: StoredValue::new_local(LOCAL_REVISION_BASE),
            commit_sequence: StoredValue::new_local(0),
        }
    }

    pub(in crate::app) fn provide() -> Self {
        if let Some(existing) = use_context::<Self>() {
            return existing;
        }
        let editor = Self::new();
        provide_context(editor);
        editor
    }

    /// Presentation-only |D| tint scale (micrometres per full colour; 0 = off).
    pub(in crate::app) fn tint_um(self) -> f32 {
        self.tint_um.get()
    }

    pub(in crate::app) fn dragging(self) -> bool {
        self.drag.with_value(Option::is_some)
    }

    fn next_local_revision(self) -> u64 {
        self.local_revision.update_value(|value| *value += 1);
        self.local_revision.get_value()
    }

    pub(in crate::app) fn can_undo(self, session: Session, layer_id: u64) -> bool {
        let Some(key) = undo_key(session, layer_id) else {
            return false;
        };
        self.undo
            .with_value(|undo| undo.get(&key).is_some_and(|stack| !stack.is_empty()))
    }
}

/// Mapping between pane (reference voxel) coordinates and one layer's NGFF physical frame.
#[derive(Clone, Copy)]
struct LayerFrame {
    reference: LayerTransformValue,
    layer: LayerTransformValue,
    axes: (usize, usize, usize),
    cut: f64,
}

impl LayerFrame {
    fn physical(self, pane: [f64; 2]) -> [f64; 3] {
        let mut voxel = [0.0; 3];
        voxel[self.axes.0] = pane[0];
        voxel[self.axes.1] = pane[1];
        voxel[self.axes.2] = self.cut;
        let local = self
            .layer
            .placement
            .inverse_point(self.reference.voxel_to_world(voxel));
        std::array::from_fn(|d| local[d] - self.layer.scale[d] * 0.5)
    }

    fn pane(self, physical: [f64; 3]) -> [f64; 2] {
        let world = self.layer.placement.transform_point(std::array::from_fn(|d| {
            physical[d] + self.layer.scale[d] * 0.5
        }));
        let voxel = self.reference.world_to_voxel(world);
        [voxel[self.axes.0], voxel[self.axes.1]]
    }
}

fn reference_layer(layers: &[LayerChannelSummary]) -> Option<&LayerChannelSummary> {
    layers
        .iter()
        .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
        .or_else(|| layers.first())
}

/// The editable layer: the first visible layer with a displacement field.
pub(in crate::app) fn editable_layer(layers: &[LayerChannelSummary]) -> Option<&LayerChannelSummary> {
    layers
        .iter()
        .find(|layer| layer.visible && layer.deformation.is_some())
}

/// Whether the field's two axes are exactly this pane's in-plane axes (knots are editable).
fn pane_field_axes(field: &BSplineDisplacementV1, plane: Plane) -> Option<bool> {
    let [a, b] = field.axis_indices().ok()?;
    let (h, v, _) = plane.axes();
    if a == h && b == v {
        Some(false)
    } else if a == v && b == h {
        Some(true)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct KnotGlyph {
    pub(in crate::app) i: usize,
    pub(in crate::app) j: usize,
    /// Undisplaced knot and the point where its tissue is now displayed, pane coordinates.
    pub(in crate::app) base: [f64; 2],
    pub(in crate::app) handle: [f64; 2],
    pub(in crate::app) magnitude_um: f64,
}

fn glyphs(
    layer: &LayerChannelSummary,
    reference: &LayerChannelSummary,
    plane: Plane,
    cut: u32,
    bounds: [f64; 4],
) -> Option<(Vec<KnotGlyph>, bool)> {
    let deformation = layer.deformation.as_ref()?;
    let field = &deformation.field;
    let swapped = pane_field_axes(field, plane)?;
    let frame = LayerFrame {
        reference: reference.transform,
        layer: layer.transform,
        axes: plane.axes(),
        cut: f64::from(cut) + 0.5,
    };
    let [a, b] = field.axis_indices().ok()?;
    let template = frame.physical([0.0, 0.0]);
    let mut out = Vec::new();
    for i in 0..field.ny() {
        for j in 0..field.nx() {
            let knot = field.knot_position(i, j);
            let mut base = template;
            base[a] = knot[0];
            base[b] = knot[1];
            let base = frame.pane(base);
            let margin = (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) * 0.05;
            // Cheap reject before solving for the displayed position: a displaced handle stays
            // within the field bound of its knot, which is far smaller than half a view.
            let reach = (bounds[2] - bounds[0]).max(bounds[3] - bounds[1]) * 0.5;
            if base[0] < bounds[0] - reach
                || base[0] > bounds[2] + reach
                || base[1] < bounds[1] - reach
                || base[1] > bounds[3] + reach
            {
                continue;
            }
            let shown = displayed_position(field, knot);
            let mut handle = template;
            handle[a] = shown[0];
            handle[b] = shown[1];
            let handle = frame.pane(handle);
            if handle[0] < bounds[0] - margin
                || handle[0] > bounds[2] + margin
                || handle[1] < bounds[1] - margin
                || handle[1] > bounds[3] + margin
            {
                continue;
            }
            let d = field.displacement(knot);
            out.push(KnotGlyph {
                i,
                j,
                base,
                handle,
                magnitude_um: d[0].hypot(d[1]),
            });
            if out.len() > MAX_DRAWN_KNOTS {
                return None;
            }
        }
    }
    let _ = swapped;
    Some((out, true))
}

/// In a pane that contains one field axis and cuts the other (XZ/YZ for an x/y field), the
/// knot row nearest the cut is shown as lines at its knots' displayed positions.
fn side_lines(
    layer: &LayerChannelSummary,
    reference: &LayerChannelSummary,
    plane: Plane,
    cut: u32,
) -> Option<(Vec<(f64, f64)>, bool)> {
    let field = &layer.deformation.as_ref()?.field;
    let [a, b] = field.axis_indices().ok()?;
    let (h, v, c) = plane.axes();
    // `along` = the field axis lying in the pane; `across` = the field axis this pane cuts.
    let (along_is_a, in_h) = if c == b && (h == a || v == a) {
        (true, h == a)
    } else if c == a && (h == b || v == b) {
        (false, h == b)
    } else {
        return None;
    };
    let frame = LayerFrame {
        reference: reference.transform,
        layer: layer.transform,
        axes: plane.axes(),
        cut: f64::from(cut) + 0.5,
    };
    let centre = frame.physical([0.0, 0.0]);
    let (cut_phys, spacing, origin, count) = if along_is_a {
        (centre[b], field.spacing_um[1], field.origin_um[1], field.ny())
    } else {
        (centre[a], field.spacing_um[0], field.origin_um[0], field.nx())
    };
    let nearest = ((cut_phys - origin) / spacing).round();
    if nearest < 0.0 || nearest >= count as f64 {
        return None;
    }
    let nearest = nearest as usize;
    let others = if along_is_a { field.nx() } else { field.ny() };
    let mut lines = Vec::with_capacity(others);
    for k in 0..others {
        let (i, j) = if along_is_a { (nearest, k) } else { (k, nearest) };
        let knot = field.knot_position(i, j);
        let shown = displayed_position(field, knot);
        let mut point = centre;
        point[a] = shown[0];
        point[b] = shown[1];
        let pane = frame.pane(point);
        let d = field.displacement(knot);
        lines.push((if in_h { pane[0] } else { pane[1] }, d[0].hypot(d[1])));
    }
    Some((lines, in_h))
}

fn magnitude_colour(magnitude: f64, scale: f64) -> String {
    let m = (magnitude / scale.max(1.0)).clamp(0.0, 1.0);
    let (r, g, b) = if m < 0.5 {
        let t = m * 2.0;
        (0.1 + 0.0 * t, 0.6 + 0.3 * t, 1.0 - 0.7 * t)
    } else {
        let t = m * 2.0 - 1.0;
        (0.1 + 0.9 * t, 0.9 - 0.75 * t, 0.3 - 0.2 * t)
    };
    format!(
        "rgb({},{},{})",
        (r * 255.0) as u8,
        (g * 255.0) as u8,
        (b * 255.0) as u8
    )
}

/// SVG knot overlay for one orthogonal pane (`viewBox` in reference voxel coordinates).
pub(in crate::app) fn knot_overlay(
    session: Session,
    plane: Plane,
    viewport: impl Fn() -> Option<crate::app::services::plane_viewport::PlaneViewport>
        + Send
        + Sync
        + 'static,
) -> impl IntoView {
    let editor = use_context::<DeformationEditor>();
    move || {
        let (Some(editor), Some(viewport)) = (editor, viewport()) else {
            return ().into_any();
        };
        if !editor.show_knots.get() && !editor.show_arrows.get() {
            return ().into_any();
        }
        let layers = session.resources.workspace().layers.get();
        let (Some(layer), Some(reference)) = (editable_layer(&layers), reference_layer(&layers))
        else {
            return ().into_any();
        };
        let Some(shape) = session.resources.workspace().voxel_shape.get() else {
            return ().into_any();
        };
        let bounds = viewport.unclipped_bounds();
        let (h_axis, v_axis, _) = plane.axes();
        let content = viewport.content_bounds();
        let pixel = viewport.isotropic_pixel_radius(1.0);
        let Some((glyphs, _)) = glyphs(layer, reference, plane, viewport.cut, bounds) else {
            let Some((lines, vertical)) = side_lines(layer, reference, plane, viewport.cut) else {
                return ().into_any();
            };
            if !editor.show_knots.get() {
                return ().into_any();
            }
            let scale = layer
                .deformation
                .as_ref()
                .map(|deformation| {
                    let [a, b] = deformation.field.max_abs_control();
                    a.max(b)
                })
                .unwrap_or(1.0);
            let extent = [f64::from(shape[h_axis]), f64::from(shape[v_axis])];
            return view! {
                <svg class="annotation-overlay deformation-overlay"
                    style:left=format!("{}px", content[0]) style:top=format!("{}px", content[1])
                    style:width=format!("{}px", content[2]) style:height=format!("{}px", content[3])
                    viewBox=format!("0 0 {} {}", shape[h_axis], shape[v_axis]) preserveAspectRatio="none">
                    {lines.into_iter().map(|(position, magnitude)| {
                        let colour = magnitude_colour(magnitude, scale);
                        let (x1, y1, x2, y2) = if vertical {
                            (position, 0.0, position, extent[1])
                        } else {
                            (0.0, position, extent[0], position)
                        };
                        view! {
                            <line x1=x1 y1=y1 x2=x2 y2=y2 stroke=colour stroke-opacity="0.7"
                                stroke-width=1.0 * pixel stroke-dasharray=format!("{} {}", 4.0 * pixel, 4.0 * pixel)/>
                        }
                    }).collect_view()}
                </svg>
            }
            .into_any();
        };
        let max_ctrl = layer
            .deformation
            .as_ref()
            .map(|deformation| {
                let [a, b] = deformation.field.max_abs_control();
                a.max(b)
            })
            .unwrap_or(1.0);
        let editing = editor.edit.get();
        let hovered = editor.hovered.get();
        let show_knots = editor.show_knots.get();
        let show_arrows = editor.show_arrows.get();
        let layer_id = layer.layer_id;
        view! {
            <svg class="annotation-overlay deformation-overlay"
                style:left=format!("{}px", content[0]) style:top=format!("{}px", content[1])
                style:width=format!("{}px", content[2]) style:height=format!("{}px", content[3])
                viewBox=format!("0 0 {} {}", shape[h_axis], shape[v_axis]) preserveAspectRatio="none">
                {glyphs.into_iter().map(|glyph| {
                    let colour = magnitude_colour(glyph.magnitude_um, max_ctrl);
                    let active = hovered == Some((layer_id, glyph.i, glyph.j));
                    let radius = if active { 6.5 } else if editing { 4.5 } else { 3.0 } * pixel;
                    view! {
                        {show_arrows.then(|| view! {
                            <line x1=glyph.base[0] y1=glyph.base[1] x2=glyph.handle[0] y2=glyph.handle[1]
                                stroke=colour.clone() stroke-width=1.5 * pixel stroke-opacity="0.95"/>
                            <circle cx=glyph.base[0] cy=glyph.base[1] r=1.2 * pixel fill=colour.clone() fill-opacity="0.8"/>
                        })}
                        {show_knots.then(|| view! {
                            <circle class="deformation-knot" cx=glyph.handle[0] cy=glyph.handle[1] r=radius
                                fill=if editing { "rgba(0,0,0,0.35)" } else { "none" }
                                stroke=if active { "#ffffff".to_owned() } else { colour.clone() }
                                stroke-width=1.5 * pixel>
                                <title>{format!("knot ({}, {}) |D| = {:.1} µm", glyph.i, glyph.j, glyph.magnitude_um)}</title>
                            </circle>
                        })}
                    }
                }).collect_view()}
            </svg>
        }
        .into_any()
    }
}

fn hit_knot(
    session: Session,
    plane: Plane,
    viewport: crate::app::services::plane_viewport::PlaneViewport,
    at: [f64; 2],
) -> Option<(u64, usize, usize)> {
    let layers = session.resources.workspace().layers.get_untracked();
    let layer = editable_layer(&layers)?;
    let reference = reference_layer(&layers)?;
    let (glyphs, _) = glyphs(layer, reference, plane, viewport.cut, viewport.unclipped_bounds())?;
    let radius = viewport.isotropic_pixel_radius(9.0);
    glyphs
        .into_iter()
        .map(|glyph| {
            let distance = (glyph.handle[0] - at[0]).hypot(glyph.handle[1] - at[1]);
            (distance, glyph)
        })
        .filter(|(distance, _)| *distance <= radius)
        .min_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, glyph)| (layer.layer_id, glyph.i, glyph.j))
}

/// Start a knot drag if editing is on and the pointer is on a knot. Returns true if consumed.
pub(in crate::app) fn begin_drag(
    session: Session,
    plane: Plane,
    viewport: Option<crate::app::services::plane_viewport::PlaneViewport>,
    at: [f64; 2],
    pointer_id: i32,
) -> bool {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return false;
    };
    if !editor.edit.get_untracked() || !editor.show_knots.get_untracked() {
        return false;
    }
    let Some(viewport) = viewport else {
        return false;
    };
    let Some((layer_id, i, j)) = hit_knot(session, plane, viewport, at) else {
        return false;
    };
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return false;
    };
    let Some(reference) = reference_layer(&layers) else {
        return false;
    };
    let Some(deformation) = layer.deformation.as_ref() else {
        return false;
    };
    let field = deformation.field.clone();
    let frame = LayerFrame {
        reference: reference.transform,
        layer: layer.transform,
        axes: plane.axes(),
        cut: f64::from(viewport.cut) + 0.5,
    };
    let Ok([a, b]) = field.axis_indices() else {
        return false;
    };
    let pointer = frame.physical(at);
    let handle = displayed_position(&field, field.knot_position(i, j));
    editor.drag.set_value(Some(KnotDrag {
        layer_id,
        pointer_id,
        i,
        j,
        start: field,
        offset: [handle[0] - pointer[a], handle[1] - pointer[b]],
        moved: false,
    }));
    editor.hovered.set(Some((layer_id, i, j)));
    true
}

/// Continue a knot drag. Returns true if the event belonged to a drag.
pub(in crate::app) fn drag_to(
    session: Session,
    plane: Plane,
    viewport: Option<crate::app::services::plane_viewport::PlaneViewport>,
    at: [f64; 2],
    pointer_id: i32,
) -> bool {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return false;
    };
    let Some(mut drag) = editor.drag.get_value() else {
        if editor.edit.get_untracked() && editor.show_knots.get_untracked() {
            let hovered = viewport.and_then(|viewport| hit_knot(session, plane, viewport, at));
            if editor.hovered.get_untracked() != hovered {
                editor.hovered.set(hovered);
            }
        }
        return false;
    };
    if drag.pointer_id != pointer_id {
        return true;
    }
    let Some(viewport) = viewport else {
        return true;
    };
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(reference) = reference_layer(&layers) else {
        return true;
    };
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == drag.layer_id) else {
        return true;
    };
    let frame = LayerFrame {
        reference: reference.transform,
        layer: layer.transform,
        axes: plane.axes(),
        cut: f64::from(viewport.cut) + 0.5,
    };
    let Ok([a, b]) = drag.start.axis_indices() else {
        return true;
    };
    let pointer = frame.physical(at);
    let target = [pointer[a] + drag.offset[0], pointer[b] + drag.offset[1]];
    let (field, clamped) = solve_knot_fold_safe(&drag.start, drag.i, drag.j, target);
    let held = clamped.then(|| (layer.instance_id.clone(), drag.i, drag.j));
    if editor.clamped.get_untracked() != held {
        editor.clamped.set(held);
    }
    drag.moved = true;
    editor.drag.set_value(Some(drag.clone()));
    apply_local(session, editor, drag.layer_id, field);
    true
}

/// Finish a knot drag: push the start grid to undo and commit to the server.
pub(in crate::app) fn end_drag(session: Session, pointer_id: i32) -> bool {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return false;
    };
    let Some(drag) = editor.drag.get_value() else {
        return false;
    };
    if drag.pointer_id != pointer_id {
        return true;
    }
    editor.drag.set_value(None);
    if !drag.moved {
        return true;
    }
    push_undo(session, editor, drag.layer_id, drag.start);
    let layers = session.resources.workspace().layers.get_untracked();
    if let Some(field) = layers
        .iter()
        .find(|layer| layer.layer_id == drag.layer_id)
        .and_then(|layer| layer.deformation.as_ref())
        .map(|deformation| deformation.field.clone())
    {
        commit(session, editor, drag.layer_id, Some(field), "knot drag");
    }
    true
}

pub(in crate::app) fn cancel_drag(session: Session) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    if let Some(drag) = editor.drag.get_value() {
        editor.drag.set_value(None);
        apply_local(session, editor, drag.layer_id, drag.start);
    }
}

/// The undo-stack key of a workspace layer: its primary dataset and image instance.
fn undo_key(session: Session, layer_id: u64) -> Option<String> {
    let dataset = session.identity.dataset().get_untracked()?;
    session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .map(|layer| format!("{dataset}\u{1f}{}", layer.instance_id))
    })
}

fn push_undo(
    session: Session,
    editor: DeformationEditor,
    layer_id: u64,
    field: BSplineDisplacementV1,
) {
    let Some(key) = undo_key(session, layer_id) else {
        return;
    };
    editor.undo.update_value(|undo| {
        let stack = undo.entry(key).or_default();
        stack.push(field);
        if stack.len() > MAX_UNDO {
            stack.remove(0);
        }
    });
}

/// Show `field` immediately with a browser-local revision; the server is not contacted.
fn apply_local(session: Session, editor: DeformationEditor, layer_id: u64, field: BSplineDisplacementV1) {
    let mut layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter_mut().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    layer.deformation = Some(LayerDeformation {
        revision: editor.next_local_revision(),
        origin: "edited".into(),
        field,
    });
    session.resources.workspace().image_layers_loaded(layers);
}

/// Persist (or with `None`, reload from the dataset sidecar) and adopt the server revision.
fn commit(
    session: Session,
    editor: DeformationEditor,
    layer_id: u64,
    field: Option<BSplineDisplacementV1>,
    reason: &str,
) {
    let Some(dataset) = session.identity.dataset().get_untracked() else {
        return;
    };
    let origin = session.identity.origin().get_untracked();
    editor.commit_sequence.update_value(|value| *value += 1);
    let sequence = editor.commit_sequence.get_value();
    let reload = field.is_none();
    let edit = LayerDeformationEdit {
        field,
        reason: Some(reason.to_owned()),
    };
    spawn_local(async move {
        let path = newvolim_api_contracts::endpoints::DatasetLayerPath {
            dataset: dataset.clone(),
            layer: layer_id,
        };
        let empty = newvolim_protocol::NoParameters {};
        let result = if reload {
            match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DisplayLayerDeformationReload,
            >(&origin, &path, &empty)
            {
                Ok(target) => post_route(&target, &()).await.map_err(|e| e.to_string()),
                Err(error) => Err(error),
            }
        } else {
            match crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::DisplayLayerDeformation,
            >(&origin, &path, &empty)
            {
                Ok(target) => put_route(&target, &edit).await.map_err(|e| e.to_string()),
                Err(error) => Err(error),
            }
        };
        // A newer local edit or commit supersedes this response.
        if editor.commit_sequence.get_value() != sequence || editor.dragging() {
            return;
        }
        match result {
            Ok(layers) => {
                if session.identity.dataset().get_untracked().as_deref() == Some(dataset.as_str()) {
                    session.resources.workspace().image_layers_loaded(layers);
                    // The server 3D renderer reads the committed field; 2D already shows it.
                    session.request_volume();
                    session.shell.status("Deformation saved");
                }
            }
            Err(message) => session.fail(format!("Could not save the deformation: {message}")),
        }
    });
}

pub(in crate::app) fn undo(session: Session, layer_id: u64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(key) = undo_key(session, layer_id) else {
        return;
    };
    let mut previous = None;
    editor.undo.update_value(|undo| {
        previous = undo.get_mut(&key).and_then(Vec::pop);
    });
    if let Some(field) = previous {
        editor.clamped.set(None);
        apply_local(session, editor, layer_id, field.clone());
        commit(session, editor, layer_id, Some(field), "undo");
    }
}

/// The current workspace layer id of an image instance.
fn current_layer_id(session: Session, instance_id: &str) -> Option<u64> {
    session
        .resources
        .workspace()
        .layers
        .with_untracked(|layers| {
            layers
                .iter()
                .find(|layer| layer.instance_id == instance_id)
                .map(|layer| layer.layer_id)
        })
}

fn current_field(session: Session, layer_id: u64) -> Option<BSplineDisplacementV1> {
    session
        .resources
        .workspace()
        .layers
        .get_untracked()
        .iter()
        .find(|layer| layer.layer_id == layer_id)
        .and_then(|layer| layer.deformation.as_ref())
        .map(|deformation| deformation.field.clone())
}

pub(in crate::app) fn reset_to_file(session: Session, layer_id: u64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    if let Some(field) = current_field(session, layer_id) {
        push_undo(session, editor, layer_id, field);
    }
    editor.clamped.set(None);
    commit(session, editor, layer_id, None, "reset to sidecar");
}

pub(in crate::app) fn zero_field(session: Session, layer_id: u64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(field) = current_field(session, layer_id) else {
        return;
    };
    push_undo(session, editor, layer_id, field.clone());
    editor.clamped.set(None);
    let mut zero = field;
    for plane in &mut zero.ctrl_um {
        for row in plane {
            row.iter_mut().for_each(|value| *value = 0.0);
        }
    }
    apply_local(session, editor, layer_id, zero.clone());
    commit(session, editor, layer_id, Some(zero), "zero field");
}

/// The interchange document with provenance, as downloaded or copied by the user.
pub(in crate::app) fn export_document(layer: &LayerChannelSummary) -> Option<String> {
    let deformation = layer.deformation.as_ref()?;
    let mut field = deformation.field.clone();
    field.extra.insert(
        "rozt".into(),
        serde_json::json!({
            "instanceId": layer.instance_id,
            "datasetId": layer.dataset_id,
            "sourcePath": layer.source_path,
            "sourceRevision": layer.source_revision,
            "revision": deformation.revision,
            "origin": deformation.origin,
            "exportedAtMs": js_sys::Date::now() as u64,
        }),
    );
    serde_json::to_string_pretty(&field).ok()
}

fn download_text(name: &str, text: &str) -> Result<(), String> {
    use wasm_bindgen::JsCast;
    let parts = js_sys::Array::of1(&wasm_bindgen::JsValue::from_str(text));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("application/json");
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options)
        .map_err(|error| format!("{error:?}"))?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|error| format!("{error:?}"))?;
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("no document")?;
    let anchor = document
        .create_element("a")
        .map_err(|error| format!("{error:?}"))?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "anchor element")?;
    anchor.set_href(&url);
    anchor.set_download(name);
    anchor.click();
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(())
}

/// Layer-card controls for a displaced image layer.
#[component]
pub(in crate::app) fn DeformationControls(layer: LayerChannelSummary) -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(editor) = use_context::<DeformationEditor>() else {
        return ().into_any();
    };
    let Some(deformation) = layer.deformation.clone() else {
        return ().into_any();
    };
    // The card is keyed by instance and outlives scene reinstalls that renumber layer ids
    // (e.g. restoring a shared view), so each action resolves the instance's current id.
    let instance_id = StoredValue::new(layer.instance_id.clone());
    let card_layer_id = layer.layer_id;
    let layer_id =
        move || current_layer_id(session, &instance_id.get_value()).unwrap_or(card_layer_id);
    let field = &deformation.field;
    let [max_a, max_b] = field.max_abs_control();
    let summary = format!(
        "B-spline {}×{} knots, {:.0}×{:.0} µm, max |c| {:.0} µm ({}{})",
        field.nx(),
        field.ny(),
        field.spacing_um[0],
        field.spacing_um[1],
        max_a.max(max_b),
        deformation.origin,
        if deformation.revision >= LOCAL_REVISION_BASE { ", unsaved" } else { "" },
    );
    let api = format!(
        "{}/v1/datasets/{}/deformations",
        session.identity.origin().get_untracked(),
        session.identity.dataset().get_untracked().unwrap_or_default()
    );
    let file_name = format!("{}.bspline_displacement_v1.json", layer.instance_id);
    let export_layer = StoredValue::new(layer);
    // Live fold bound of the layer's current grid (the summary above is the loaded grid).
    let fold_bound = move || {
        let instance = instance_id.get_value();
        session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .find(|layer| layer.instance_id == instance)
                .and_then(|layer| layer.deformation.as_ref())
                .map(|deformation| {
                    (deformation.field.max_jacobian_entry(), deformation.field.exceeds_fold_limit())
                })
        })
    };
    let clamped_knot = move || {
        editor
            .clamped
            .get()
            .filter(|(instance, _, _)| *instance == instance_id.get_value())
            .map(|(_, i, j)| (i, j))
    };
    view! {
        <div class="deformation-controls">
            <div class="hint" title=api.clone()>{summary}</div>
            <div class="hint deformation-fold" title=format!(
                "Largest neighbour coefficient difference over the knot spacing; it bounds every \
                 Jacobian entry. Edits are clamped at {BSPLINE_MAX_JACOBIAN_ENTRY} so the field cannot fold.")>
                {move || fold_bound().map(|(bound, _)| format!("fold bound {bound:.3} (edit limit {BSPLINE_MAX_JACOBIAN_ENTRY})"))}
                {move || fold_bound().filter(|(_, exceeds)| *exceeds).map(|_| view! {
                    <span class="error deformation-exceeds">" exceeds the fold limit (as loaded)"</span>
                })}
                {move || clamped_knot().map(|(i, j)| view! {
                    <span class="deformation-clamped" style="color:#e8a33d">{format!(" knot ({i}, {j}) clamped at the limit")}</span>
                })}
            </div>
            <div class="hint">"2D panes update while dragging; the server 3D view updates when a knot is released."</div>
            <div class="row">
                <label><input type="checkbox" prop:checked=move || editor.show_knots.get()
                    on:change=move |ev| editor.show_knots.set(event_target_checked(&ev))/>"Knots"</label>
                <label><input type="checkbox" prop:checked=move || editor.show_arrows.get()
                    on:change=move |ev| editor.show_arrows.set(event_target_checked(&ev))/>"Arrows"</label>
                <label title="Drag knots in an XY pane to edit the displacement"><input type="checkbox" prop:checked=move || editor.edit.get()
                    on:change=move |ev| editor.edit.set(event_target_checked(&ev))/>"Edit"</label>
                <label title="Tint warped pixels by |D| (0 = off)">"|D| tint µm "
                    <input type="number" min="0" step="25" style="width:4.5em" prop:value=move || editor.tint_um.get().to_string()
                        on:change=move |ev| {
                            let value = event_target_value(&ev).parse::<f32>().unwrap_or(0.0).max(0.0);
                            editor.tint_um.set(value);
                        }/></label>
            </div>
            <div class="row">
                <button class="plain-button" disabled=move || { let _ = session.resources.workspace().layers.get(); !editor.can_undo(session, layer_id()) }
                    on:click=move |_| undo(session, layer_id())>"Undo"</button>
                <button class="plain-button" title="Reload the dataset's bspline_displacement_v1 sidecar"
                    on:click=move |_| reset_to_file(session, layer_id())>"Reset to file"</button>
                <button class="plain-button" on:click=move |_| zero_field(session, layer_id())>"Zero"</button>
                <button class="plain-button" title="Download the edited control grid (bspline_displacement_v1)"
                    on:click=move |_| {
                        let latest = session.resources.workspace().layers.get_untracked();
                        let layer = latest.iter().find(|candidate| candidate.layer_id == layer_id()).cloned()
                            .unwrap_or_else(|| export_layer.get_value());
                        match export_document(&layer).ok_or_else(|| "no deformation".to_owned())
                            .and_then(|text| download_text(&file_name, &text)) {
                            Ok(()) => session.shell.status("Deformation downloaded"),
                            Err(message) => session.fail(message),
                        }
                    }>"Download JSON"</button>
            </div>
        </div>
    }
    .into_any()
}
