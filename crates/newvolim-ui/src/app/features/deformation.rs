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
    BSplineDisplacementV1, ImageInstancePlacementEdit, LayerChannelSummary, LayerDeformation,
    KnotIndex, RigidPlacement, BSPLINE_MAX_JACOBIAN_ENTRY,
    LayerDeformationEdit, LayerTransformValue, OrthogonalPlane as Plane,
};
use crate::plane_warp::displayed_position;
use std::collections::HashMap;

mod selection;
mod volume_knots;
mod volume_view;

pub(in crate::app) use volume_view::DeformVolumeKnots;

pub(in crate::app) use selection::{
    pivot_is_custom, reset_pivot, rotate_selection, routing, selection_count,
    set_selection, KnotModifiers, Routing, SelectionEdit,
};

const MAX_UNDO: usize = 128;
/// Default proportional-editing radius (knot spacings): single-knot drags carry their
/// neighbours along, so they are not stopped at once by the fold limit.
const DEFAULT_FALLOFF_SPACINGS: f64 = 2.0;
/// Most knots of one grid layer computed for a pane (beyond, the pane shows no handles).
const MAX_DRAWN_KNOTS: usize = 65_536;
/// Browser-local revisions live in a disjoint range from server revisions.
const LOCAL_REVISION_BASE: u64 = 1 << 62;

/// One undo/redo state of a displaced layer: its field and its canonical rigid placement.
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    field: BSplineDisplacementV1,
    placement: RigidPlacement,
}

/// UI state for every deformation-capable pane in one workspace.
#[derive(Clone, Copy)]
pub(in crate::app) struct DeformationEditor {
    show_knots: RwSignal<bool>,
    show_arrows: RwSignal<bool>,
    edit: RwSignal<bool>,
    /// |D| tint scale in micrometres; 0 disables the tint.
    tint_um: RwSignal<f32>,
    /// Knot handle size multiplier.
    knot_size: RwSignal<f64>,
    /// Image instance the Deform tools act on; `None` = the first visible displaced layer.
    target: RwSignal<Option<String>>,
    /// Incremented to ask the ribbon to show the Deform tab.
    open_requests: RwSignal<u64>,
    /// Incremented whenever an undo or redo stack changes (button state).
    history: RwSignal<u64>,
    redo: StoredValue<HashMap<String, Vec<Snapshot>>, LocalStorage>,
    /// Proportional-editing radius in knot spacings (0 = off).
    falloff: RwSignal<f64>,
    /// Last pointer position over a pane (for G/R and the rotate menu's plane).
    hover_at: StoredValue<Option<(Plane, [f64; 2], crate::app::services::plane_viewport::PlaneViewport)>, LocalStorage>,
    /// Selected knots `[j, i, k]` of one instance's field.
    selection: RwSignal<Option<(String, std::collections::BTreeSet<KnotIndex>)>>,
    /// User-placed gizmo pivot (field-axis physical coordinates) of one instance.
    pivot: RwSignal<Option<(String, [f64; 3])>>,
    /// Rectangle being dragged: pane and pane-coordinate corners.
    rect: RwSignal<Option<(Plane, [f64; 4])>>,
    /// Fraction of the latest gizmo motion that the fold limit allowed (`None` = not limited).
    limited: RwSignal<Option<f64>>,
    gesture: StoredValue<Option<selection::Gesture>, LocalStorage>,
    /// Max change of the displayed mapping reported by the latest "Refit rigid" of an instance.
    refit_report: RwSignal<Option<(String, f64)>>,
    /// An approximate grid change (coarsen, crop) waiting for Apply, with its max |delta D|.
    pending: RwSignal<Option<PendingGrid>>,
    hovered: RwSignal<Option<(u64, KnotIndex)>>,
    /// Per-layer undo stacks keyed by [`undo_key`] (primary dataset and image instance), not
    /// by layer id: scene reinstalls renumber layer ids between an edit and its undo.
    undo: StoredValue<HashMap<String, Vec<Snapshot>>, LocalStorage>,
    local_revision: StoredValue<u64, LocalStorage>,
    commit_sequence: StoredValue<u64, LocalStorage>,
}

impl DeformationEditor {
    pub(in crate::app) fn new() -> Self {
        Self {
            show_knots: RwSignal::new(false),
            show_arrows: RwSignal::new(false),
            edit: RwSignal::new(false),
            tint_um: RwSignal::new(0.0),
            knot_size: RwSignal::new(1.0),
            target: RwSignal::new(None),
            open_requests: RwSignal::new(0),
            history: RwSignal::new(0),
            redo: StoredValue::new_local(HashMap::new()),
            falloff: RwSignal::new(DEFAULT_FALLOFF_SPACINGS),
            hover_at: StoredValue::new_local(None),
            selection: RwSignal::new(None),
            pivot: RwSignal::new(None),
            rect: RwSignal::new(None),
            limited: RwSignal::new(None),
            gesture: StoredValue::new_local(None),
            refit_report: RwSignal::new(None),
            pending: RwSignal::new(None),
            hovered: RwSignal::new(None),
            undo: StoredValue::new_local(HashMap::new()),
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
        selection::install_keys(editor);
        editor
    }

    /// Presentation-only |D| tint scale (micrometres per full colour; 0 = off).
    pub(in crate::app) fn tint_um(self) -> f32 {
        self.tint_um.get()
    }

    pub(in crate::app) fn dragging(self) -> bool {
        self.gesture.with_value(Option::is_some)
    }

    fn next_local_revision(self) -> u64 {
        self.local_revision.update_value(|value| *value += 1);
        self.local_revision.get_value()
    }

    pub(in crate::app) fn can_undo(self, session: Session, layer_id: u64) -> bool {
        self.history.track();
        let Some(key) = undo_key(session, layer_id) else {
            return false;
        };
        self.undo
            .with_value(|undo| undo.get(&key).is_some_and(|stack| !stack.is_empty()))
    }

    pub(in crate::app) fn can_redo(self, session: Session, layer_id: u64) -> bool {
        self.history.track();
        let Some(key) = undo_key(session, layer_id) else {
            return false;
        };
        self.redo
            .with_value(|redo| redo.get(&key).is_some_and(|stack| !stack.is_empty()))
    }

    /// Show the Deform ribbon tab (for links from the layer card).
    pub(in crate::app) fn request_open(self) {
        self.open_requests.update(|value| *value += 1);
    }

    /// Reactive count of "show the Deform tab" requests.
    pub(in crate::app) fn open_requests(self) -> u64 {
        self.open_requests.get()
    }

    pub(in crate::app) fn open_requests_untracked(self) -> u64 {
        self.open_requests.get_untracked()
    }

    pub(in crate::app) fn target(self) -> Option<String> {
        self.target.get()
    }

    pub(in crate::app) fn set_target(self, instance: Option<String>) {
        self.target.set(instance);
    }

    pub(in crate::app) fn show_knots(self) -> bool {
        self.show_knots.get()
    }

    pub(in crate::app) fn set_show_knots(self, value: bool) {
        self.show_knots.set(value);
    }

    pub(in crate::app) fn show_arrows(self) -> bool {
        self.show_arrows.get()
    }

    pub(in crate::app) fn set_show_arrows(self, value: bool) {
        self.show_arrows.set(value);
    }

    pub(in crate::app) fn editing(self) -> bool {
        self.edit.get()
    }

    pub(in crate::app) fn set_editing(self, value: bool) {
        self.edit.set(value);
    }

    pub(in crate::app) fn set_tint_um(self, value: f32) {
        self.tint_um.set(value.max(0.0));
    }

    pub(in crate::app) fn knot_size(self) -> f64 {
        self.knot_size.get()
    }

    pub(in crate::app) fn set_knot_size(self, value: f64) {
        self.knot_size.set(value.clamp(0.25, 4.0));
    }

    pub(in crate::app) fn show_knots_untracked(self) -> bool {
        self.show_knots.get_untracked()
    }

    pub(in crate::app) fn show_arrows_untracked(self) -> bool {
        self.show_arrows.get_untracked()
    }

    /// Fraction of the latest motion the fold limit allowed, when it was limited (reactive).
    pub(in crate::app) fn limited(self) -> Option<f64> {
        self.limited.get()
    }

    /// Proportional-editing radius in knot spacings (0 = off).
    pub(in crate::app) fn falloff(self) -> f64 {
        self.falloff.get()
    }

    pub(in crate::app) fn set_falloff(self, value: f64) {
        self.falloff.set(if value.is_finite() { value.clamp(0.0, 8.0) } else { 0.0 });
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
    fn new(
        layer: &LayerChannelSummary,
        reference: &LayerChannelSummary,
        plane: Plane,
        cut: u32,
    ) -> Self {
        Self {
            reference: reference.transform,
            layer: layer.transform,
            axes: plane.axes(),
            cut: f64::from(cut) + 0.5,
        }
    }

    /// Pane point to world (scene physical) coordinates, the frame rigid placements act in.
    fn world(self, pane: [f64; 2]) -> [f64; 3] {
        let mut voxel = [0.0; 3];
        voxel[self.axes.0] = pane[0];
        voxel[self.axes.1] = pane[1];
        voxel[self.axes.2] = self.cut;
        self.reference.voxel_to_world(voxel)
    }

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

/// The editable layer: the targeted instance (only while it is visible with a displacement
/// field; a target that no longer exists is ignored), else the first visible displaced layer.
pub(in crate::app) fn editable_layer<'a>(
    layers: &'a [LayerChannelSummary],
    target: Option<&str>,
) -> Option<&'a LayerChannelSummary> {
    let editable = |layer: &&LayerChannelSummary| layer.visible && layer.deformation.is_some();
    match target.and_then(|target| layers.iter().find(|layer| layer.instance_id == target)) {
        Some(layer) => Some(layer).filter(editable),
        None => layers.iter().find(editable),
    }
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
    /// Knot layer along a three-axis field's third axis (0 for two axes).
    pub(in crate::app) k: usize,
    /// Undisplaced knot and the point where its tissue is now displayed, pane coordinates.
    pub(in crate::app) base: [f64; 2],
    pub(in crate::app) handle: [f64; 2],
    pub(in crate::app) magnitude_um: f64,
}

/// Knot glyphs of one pane, cached per pane: while the view, the transforms and the grid's
/// geometry stay the same, only knots within three knot indices of a changed coefficient are
/// recomputed (a knot's displayed position depends on coefficients at most two knots away).
fn glyphs(
    layer: &LayerChannelSummary,
    reference: &LayerChannelSummary,
    plane: Plane,
    cut: u32,
) -> Option<(Vec<KnotGlyph>, bool)> {
    let field = &layer.deformation.as_ref()?.field;
    let key = GlyphKey {
        instance: layer.instance_id.clone(),
        cut: glyph_cut_key(layer, reference, plane, cut),
        layer: layer.transform,
        reference: reference.transform,
    };
    let cached = GLYPH_CACHE.with(|cache| {
        cache.borrow().get(&plane).filter(|entry| entry.key == key && same_geometry(&entry.field, field)).cloned()
    });
    let result = match cached {
        Some(entry) => {
            let changed: Vec<newvolim_protocol::KnotIndex> = field
                .knots()
                .filter(|knot| field.control3(*knot) != entry.field.control3(*knot))
                .collect();
            if changed.is_empty() {
                Some((entry.glyphs.clone(), entry.complete))
            } else if changed.len() <= 64 {
                let near = |knot: newvolim_protocol::KnotIndex| {
                    changed.iter().any(|c| (0..3).all(|d| (knot[d] as i64 - c[d] as i64).abs() <= 3))
                };
                let fresh = compute_glyphs(layer, reference, plane, cut, Some(&near))?;
                let mut glyphs: Vec<KnotGlyph> =
                    entry.glyphs.into_iter().filter(|glyph| !near([glyph.j, glyph.i, glyph.k])).collect();
                glyphs.extend(fresh.0);
                Some((glyphs, fresh.1))
            } else {
                compute_glyphs(layer, reference, plane, cut, None)
            }
        }
        None => compute_glyphs(layer, reference, plane, cut, None),
    };
    GLYPH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        match &result {
            Some((glyphs, complete)) => {
                cache.insert(plane, GlyphCacheEntry { key, field: field.clone(), glyphs: glyphs.clone(), complete: *complete });
            }
            None => {
                cache.remove(&plane);
            }
        }
    });
    result
}

#[derive(Clone, PartialEq)]
struct GlyphKey {
    instance: String,
    cut: u64,
    layer: LayerTransformValue,
    reference: LayerTransformValue,
}

#[derive(Clone)]
struct GlyphCacheEntry {
    key: GlyphKey,
    field: BSplineDisplacementV1,
    glyphs: Vec<KnotGlyph>,
    complete: bool,
}

thread_local! {
    static GLYPH_CACHE: std::cell::RefCell<HashMap<Plane, GlyphCacheEntry>> = Default::default();
}

/// The part of a pane's cut that knot glyphs depend on. With unrotated placements a pane's
/// handles move only when the shown knot layer changes (three-axis fields) or not at all (a
/// two-axis field seen face-on), so crosshair steps reuse the cached glyphs; otherwise the exact
/// cut.
fn glyph_cut_key(layer: &LayerChannelSummary, reference: &LayerChannelSummary, plane: Plane, cut: u32) -> u64 {
    let unrotated = layer.transform.placement.rotation_xyzw == [0.0, 0.0, 0.0, 1.0]
        && reference.transform.placement.rotation_xyzw == [0.0, 0.0, 0.0, 1.0];
    let Some(field) = layer.deformation.as_ref().map(|deformation| &deformation.field) else {
        return u64::from(cut);
    };
    if !unrotated {
        return u64::from(cut);
    }
    let (_, _, normal) = plane.axes();
    let Ok(axes) = field.field_axes() else {
        return u64::from(cut);
    };
    match axes.iter().position(|axis| *axis == normal) {
        None => 1 << 40,
        Some(_) if field.dims() == 3 => volume_knots::nearest_layer(layer, reference, plane, cut)
            .map_or(1 << 41, |index| (1 << 42) | index as u64),
        Some(_) => u64::from(cut),
    }
}

/// Same axes, base grid geometry and levels (coefficient changes of the base are diffed).
fn same_geometry(a: &BSplineDisplacementV1, b: &BSplineDisplacementV1) -> bool {
    a.axes == b.axes && a.origin_um == b.origin_um && a.spacing_um == b.spacing_um && a.shape == b.shape && a.levels == b.levels
}

/// Knot glyphs of one pane; with `only`, just the knots it accepts.
fn compute_glyphs(
    layer: &LayerChannelSummary,
    reference: &LayerChannelSummary,
    plane: Plane,
    cut: u32,
    only: Option<&dyn Fn(newvolim_protocol::KnotIndex) -> bool>,
) -> Option<(Vec<KnotGlyph>, bool)> {
    let deformation = layer.deformation.as_ref()?;
    let field = &deformation.field;
    if field.dims() == 3 {
        return volume_knots::glyphs(layer, reference, plane, cut, only).map(|glyphs| (glyphs, true));
    }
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
            if only.is_some_and(|only| !only([j, i, 0])) {
                continue;
            }
            let knot = field.knot_position(i, j);
            let mut base = template;
            base[a] = knot[0];
            base[b] = knot[1];
            let base = frame.pane(base);
            let shown = displayed_position(field, knot);
            let mut handle = template;
            handle[a] = shown[0];
            handle[b] = shown[1];
            let handle = frame.pane(handle);
            let d = field.displacement(knot);
            out.push(KnotGlyph {
                i,
                j,
                k: 0,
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

/// Most handles drawn in one pane (GPU points; far above any practical grid layer).
const MAX_GPU_KNOTS: usize = 65_536;

/// sRGB colour of a displacement magnitude (blue to green to red).
fn magnitude_rgb(magnitude: f64, scale: f64) -> [u8; 3] {
    let m = (magnitude / scale.max(1.0)).clamp(0.0, 1.0);
    let (r, g, b) = if m < 0.5 {
        let t = m * 2.0;
        (0.1, 0.6 + 0.3 * t, 1.0 - 0.7 * t)
    } else {
        let t = m * 2.0 - 1.0;
        (0.1 + 0.9 * t, 0.9 - 0.75 * t, 0.3 - 0.2 * t)
    };
    [(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8]
}

/// Knot handles and arrows of one pane as an instanced GPU overlay scene (pane voxel
/// coordinates), plus the hovered knot's label and position for its DOM tooltip. Built only when
/// the field, selection, hover, display options or cut change; pan and zoom only move the
/// camera, so they cost nothing here.
fn knot_scene(
    session: Session,
    editor: DeformationEditor,
    plane: Plane,
    cut: u32,
) -> Option<(crate::app::view::plane_overlay_scene::PlaneOverlayScene, Option<(String, [f64; 2])>, Vec<[f64; 8]>)> {
    use crate::app::view::plane_overlay_scene::{
        OverlayPointPrimitive, OverlayPointShape, OverlaySegmentPrimitive, PlaneOverlayScene, HANDLE_HOVERED,
        HANDLE_SELECTED,
    };
    let editing = editor.edit.get();
    let show_handles = editing || editor.show_knots.get();
    let show_arrows = editor.show_arrows.get();
    if !show_handles && !show_arrows {
        return None;
    }
    let layers = session.resources.workspace().layers.get();
    let target = editor.target.get();
    let layer = editable_layer(&layers, target.as_deref())?;
    let reference = reference_layer(&layers)?;
    let field = &layer.deformation.as_ref()?.field;
    let (glyphs, _) = glyphs(layer, reference, plane, cut)?;
    let [max_a, max_b, max_c] = field.max_abs_control3();
    let max_ctrl = (max_a.max(max_b).max(max_c) / 250.0).ceil().max(1.0) * 250.0;
    let knot_size = editor.knot_size.get().clamp(0.25, 4.0) as f32;
    let hovered = editor.hovered.get();
    let selected = selection::selected_for(editor, &layer.instance_id);
    let three_axes = field.dims() == 3;
    let _ = cut;
    let mut scene = PlaneOverlayScene { plane, cut: 0, layer_names: Vec::new(), points: Vec::new(), segments: Vec::new() };
    let mut tooltip = None;
    let mut handles = Vec::new();
    for glyph in glyphs.iter().take(MAX_GPU_KNOTS) {
        let knot = [glyph.j, glyph.i, glyph.k];
        let colour = magnitude_rgb(glyph.magnitude_um, max_ctrl);
        let position = [glyph.handle[0] as f32, glyph.handle[1] as f32];
        if show_arrows {
            scene.segments.push(OverlaySegmentPrimitive {
                from: [glyph.base[0] as f32, glyph.base[1] as f32],
                to: position,
                width_pixels: 1.5,
                rgba: [colour[0], colour[1], colour[2], 240],
                flags: 0,
            });
        }
        if !show_handles {
            continue;
        }
        let is_selected = selection::is_selected(&selected, knot);
        let active = hovered == Some((layer.layer_id, knot));
        let mut flags = 0;
        if is_selected {
            flags |= HANDLE_SELECTED;
        }
        if active {
            flags |= HANDLE_HOVERED;
            let label = if three_axes {
                format!("knot ({}, {}, {}) |D| = {:.1} µm", glyph.i, glyph.j, glyph.k, glyph.magnitude_um)
            } else {
                format!("knot ({}, {}) |D| = {:.1} µm", glyph.i, glyph.j, glyph.magnitude_um)
            };
            tooltip = Some((label, glyph.handle));
        }
        let radius = if is_selected { 4.0 } else if editing { 3.0 } else { 2.0 } * knot_size;
        let rgba = if is_selected { [255, 213, 74, 255] } else { [colour[0], colour[1], colour[2], 235] };
        scene.points.push(OverlayPointPrimitive {
            position,
            radius_pixels: radius,
            rgba,
            shape: OverlayPointShape::Circle,
            layer: None,
            flags,
        });
        handles.push([glyph.i as f64, glyph.j as f64, glyph.k as f64, glyph.handle[0], glyph.handle[1], f64::from(u8::from(is_selected)), field.dims() as f64, glyph.magnitude_um]);
    }
    Some((scene, tooltip, handles))
}

/// Knot handles of one orthogonal pane: drawn by the pane renderer as one instanced GPU point
/// layer (their count makes per-knot DOM elements far too slow), picked in code
/// ([`hit_knot`], the selection module). The selection rectangle, gizmo and side-view knot lines
/// stay in a small SVG overlay; the hovered knot's label is a DOM tooltip.
pub(in crate::app) fn knot_overlay(
    session: Session,
    plane: Plane,
    pane_id: crate::workspace_presentation::PaneId,
    workspace: crate::app::view::plane_gl_renderer::PlaneGlWorkspace,
    viewport: impl Fn() -> Option<crate::app::services::plane_viewport::PlaneViewport>
        + Send
        + Sync
        + 'static,
) -> impl IntoView {
    use crate::app::view::plane_overlay_scene::OverlayChannel;
    let editor = use_context::<DeformationEditor>();
    let viewport = std::sync::Arc::new(viewport);
    let cut = {
        let viewport = viewport.clone();
        Memo::new(move |_| viewport().map(|viewport| viewport.cut))
    };
    // Crosshair steps that keep the shown knot layer reuse the scene (see `glyph_cut_key`).
    let cut_key = Memo::new(move |_| {
        let (editor, cut) = (editor?, cut.get()?);
        let layers = session.resources.workspace().layers.get();
        let target = editor.target.get();
        let layer = editable_layer(&layers, target.as_deref())?;
        let reference = reference_layer(&layers)?;
        Some((glyph_cut_key(layer, reference, plane, cut), cut))
    });
    let scene = Memo::new(move |_| {
        let editor = editor?;
        let _ = cut_key.with(|key| key.map(|(key, _)| key));
        let cut = cut_key.with_untracked(|key| key.map(|(_, cut)| cut))?;
        knot_scene(session, editor, plane, cut)
    });
    let knot_count = Memo::new(move |_| scene.with(|scene| scene.as_ref().map_or(0, |(scene, _, _)| scene.points.len())));
    {
        let workspace = StoredValue::<_, LocalStorage>::new_local(workspace);
        Effect::new(move |_| {
            let next = scene.with(|scene| scene.as_ref().map(|(scene, _, _)| scene.clone()));
            workspace.with_value(|workspace| workspace.set_overlay_channel(pane_id, OverlayChannel::DeformKnots, next));
        });
        on_cleanup(move || {
            workspace.with_value(|workspace| workspace.set_overlay_channel(pane_id, OverlayChannel::DeformKnots, None))
        });
    }
    // Test hook (only when a test asks for it): handle positions and the pane-to-screen map.
    {
        let viewport = viewport.clone();
        Effect::new(move |_| {
            let window = web_sys::window();
            let enabled = window.as_ref().is_some_and(|window| {
                js_sys::Reflect::get(window, &"__roztTestHooks".into()).ok().is_some_and(|value| value.is_truthy())
            });
            scene.track();
            let viewport = viewport();
            if !enabled {
                return;
            }
            let handles = scene.with_untracked(|scene| scene.as_ref().map(|(_, _, handles)| handles.clone()).unwrap_or_default());
            let (Some(window), Some(viewport)) = (window, viewport) else {
                return;
            };
            let origin = viewport.voxel_to_screen([0.0, 0.0]);
            let u = viewport.voxel_to_screen([1.0, 0.0]);
            let v = viewport.voxel_to_screen([0.0, 1.0]);
            let entry = serde_json::json!({
                "handles": handles,
                "map": [origin[0], origin[1], u[0] - origin[0], u[1] - origin[1], v[0] - origin[0], v[1] - origin[1]],
            });
            let hooks = js_sys::Reflect::get(&window, &"__roztKnotHandles".into())
                .ok()
                .filter(|value| value.is_object())
                .unwrap_or_else(|| {
                    let object: wasm_bindgen::JsValue = js_sys::Object::new().into();
                    let _ = js_sys::Reflect::set(&window, &"__roztKnotHandles".into(), &object);
                    object
                });
            if let Ok(value) = js_sys::JSON::parse(&entry.to_string()) {
                let _ = js_sys::Reflect::set(&hooks, &plane.label().into(), &value);
            }
        });
    }
    // The SVG content depends on the cut and the pixel size only; a pan moves the SVG frame
    // (reactive styles below) without rebuilding it.
    let content_key = {
        let viewport = viewport.clone();
        Memo::new(move |_| viewport().map(|viewport| (viewport.cut, viewport.isotropic_pixel_radius(1.0).to_bits())))
    };
    let extras = {
        move || {
            let (editor, (cut, pixel)) = (editor?, content_key.get()?);
            let layers = session.resources.workspace().layers.get();
            let target = editor.target.get();
            let layer = editable_layer(&layers, target.as_deref())?;
            let reference = reference_layer(&layers)?;
            Some(selection::overlay_extras(editor, layer, reference, plane, cut, f64::from_bits(pixel)))
        }
    };
    let side = {
        move || {
            let (editor, (cut, pixel)) = (editor?, content_key.get()?);
            if !(editor.edit.get() || editor.show_knots.get()) {
                return None;
            }
            let layers = session.resources.workspace().layers.get();
            let target = editor.target.get();
            let layer = editable_layer(&layers, target.as_deref())?;
            let reference = reference_layer(&layers)?;
            let shape = session.resources.workspace().voxel_shape.get()?;
            let field = &layer.deformation.as_ref()?.field;
            if field.dims() == 3 {
                return None;
            }
            let (h_axis, v_axis, _) = plane.axes();
            let [max_a, max_b, max_c] = field.max_abs_control3();
            let scale = (max_a.max(max_b).max(max_c) / 250.0).ceil().max(1.0) * 250.0;
            let (lines, vertical) = side_lines(layer, reference, plane, cut)?;
            let extent = [f64::from(shape[h_axis]), f64::from(shape[v_axis])];
            let pixel = f64::from_bits(pixel);
            Some(lines.into_iter().map(|(position, magnitude)| {
                let colour = magnitude_colour(magnitude, scale);
                let (x1, y1, x2, y2) = if vertical { (position, 0.0, position, extent[1]) } else { (0.0, position, extent[0], position) };
                view! {
                    <line x1=x1 y1=y1 x2=x2 y2=y2 stroke=colour stroke-opacity="0.7"
                        stroke-width=1.0 * pixel stroke-dasharray=format!("{} {}", 4.0 * pixel, 4.0 * pixel)/>
                }
            }).collect_view())
        }
    };
    let bounds = {
        let viewport = viewport.clone();
        Memo::new(move |_| viewport().map(|viewport| viewport.content_bounds()))
    };
    let has_bounds = Memo::new(move |_| bounds.with(Option::is_some));
    let view_box = Memo::new(move |_| {
        let shape = session.resources.workspace().voxel_shape.get()?;
        let (h_axis, v_axis, _) = plane.axes();
        Some(format!("0 0 {} {}", shape[h_axis], shape[v_axis]))
    });
    let tooltip = {
        let viewport = viewport.clone();
        move || {
            let (label, at) = scene.with(|scene| scene.as_ref().and_then(|(_, tooltip, _)| tooltip.clone()))?;
            let screen = viewport()?.voxel_to_screen(at);
            Some(view! {
                <div class="deformation-knot-tooltip" style:position="absolute" style:pointer-events="none"
                    style:left=format!("{}px", screen[0] + 10.0) style:top=format!("{}px", screen[1] + 10.0)
                    style:z-index="12" style:font-size="11px" style:padding="1px 4px" style:border-radius="3px"
                    style:background="rgba(9,11,18,0.8)" style:color="#e8e8e8" style:white-space="nowrap">{label}</div>
            })
        }
    };
    let extras = StoredValue::new(std::sync::Arc::new(extras));
    let side = StoredValue::new(std::sync::Arc::new(side));
    view! {
        <span class="deformation-knot-layer" style="display:none" data-knot-count=move || knot_count.get().to_string()></span>
        {tooltip}
        {move || {
            let view_box = view_box.get()?;
            has_bounds.get().then_some(())?;
            let extras = extras.get_value();
            let side = side.get_value();
            let bound = move |index: usize| bounds.get().map_or(0.0, |content| content[index]);
            Some(view! {
                <svg class="annotation-overlay deformation-overlay"
                    style:left=move || format!("{}px", bound(0)) style:top=move || format!("{}px", bound(1))
                    style:width=move || format!("{}px", bound(2)) style:height=move || format!("{}px", bound(3))
                    viewBox=view_box preserveAspectRatio="none">
                    {move || side()}
                    {move || extras()}
                </svg>
            })
        }}
    }
}

fn hit_knot(
    session: Session,
    plane: Plane,
    viewport: crate::app::services::plane_viewport::PlaneViewport,
    at: [f64; 2],
) -> Option<(u64, KnotIndex)> {
    let layers = session.resources.workspace().layers.get_untracked();
    let target = use_context::<DeformationEditor>().and_then(|editor| editor.target.get_untracked());
    let layer = editable_layer(&layers, target.as_deref())?;
    let reference = reference_layer(&layers)?;
    let (glyphs, _) = glyphs(layer, reference, plane, viewport.cut)?;
    let radius = viewport.isotropic_pixel_radius(9.0);
    glyphs
        .into_iter()
        .map(|glyph| {
            let distance = (glyph.handle[0] - at[0]).hypot(glyph.handle[1] - at[1]);
            (distance, glyph)
        })
        .filter(|(distance, _)| *distance <= radius)
        .min_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, glyph)| (layer.layer_id, [glyph.j, glyph.i, glyph.k]))
}

/// Start a knot gesture (select, move, rotate, rectangle) if editing is on. Returns true if
/// consumed.
pub(in crate::app) fn begin_drag(
    session: Session,
    plane: Plane,
    viewport: Option<crate::app::services::plane_viewport::PlaneViewport>,
    at: [f64; 2],
    pointer_id: i32,
    modifiers: KnotModifiers,
) -> bool {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return false;
    };
    // Holding the temporary-pan key pans as usual over knots and empty space.
    if !editor.edit.get_untracked() || session.resources.annotations().temporary_pan.get_untracked()
    {
        return false;
    }
    let Some(viewport) = viewport else {
        return false;
    };
    selection::begin(session, editor, plane, viewport, at, pointer_id, modifiers).unwrap_or(false)
}

/// Continue a knot gesture, or update the hovered knot. Returns true if the event belonged to a
/// gesture.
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
    if !editor.edit.get_untracked() && !editor.dragging() {
        return false;
    }
    if selection::drag(session, editor, plane, viewport, at, pointer_id) {
        return true;
    }
    {
        let hovered = viewport.and_then(|viewport| hit_knot(session, plane, viewport, at));
        if editor.hovered.get_untracked() != hovered {
            editor.hovered.set(hovered);
        }
    }
    false
}

/// Finish a knot gesture. Returns true if the event belonged to one.
pub(in crate::app) fn end_drag(session: Session, pointer_id: i32) -> bool {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return false;
    };
    selection::end(session, editor, pointer_id)
}

pub(in crate::app) fn cancel_drag(session: Session) {
    if let Some(editor) = use_context::<DeformationEditor>() {
        selection::cancel(session, editor);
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
    let placement = current_placement(session, layer_id).unwrap_or(RigidPlacement::IDENTITY);
    push_snapshot(session, editor, layer_id, Snapshot { field, placement });
}

/// Record the state before an edit. A new edit starts a new branch: the layer's redo history
/// no longer applies.
fn push_snapshot(session: Session, editor: DeformationEditor, layer_id: u64, snapshot: Snapshot) {
    let Some(key) = undo_key(session, layer_id) else {
        return;
    };
    editor.redo.update_value(|redo| {
        redo.remove(&key);
    });
    editor.refit_report.set(None);
    push_history(editor.undo, key, snapshot);
    editor.history.update(|value| *value += 1);
}

fn push_history(
    stacks: StoredValue<HashMap<String, Vec<Snapshot>>, LocalStorage>,
    key: String,
    snapshot: Snapshot,
) {
    stacks.update_value(|stacks| {
        let stack = stacks.entry(key).or_default();
        stack.push(snapshot);
        if stack.len() > MAX_UNDO {
            stack.remove(0);
        }
    });
}

/// The layer's canonical rigid placement (world from its own physical frame).
fn current_placement(session: Session, layer_id: u64) -> Option<RigidPlacement> {
    session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .map(LayerChannelSummary::canonical_placement)
    })
}

/// Pop the newest state of `from` for this layer, push the current state onto `to`, show and
/// commit the popped state (Undo: from = undo, to = redo; Redo: the reverse). A state with a
/// different placement is committed together with it.
fn step_history(session: Session, layer_id: u64, redo: bool) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(key) = undo_key(session, layer_id) else {
        return;
    };
    let (from, to) = if redo { (editor.redo, editor.undo) } else { (editor.undo, editor.redo) };
    let mut previous = None;
    from.update_value(|stacks| {
        previous = stacks.get_mut(&key).and_then(Vec::pop);
    });
    let Some(snapshot) = previous else {
        return;
    };
    let placement_now = current_placement(session, layer_id).unwrap_or(RigidPlacement::IDENTITY);
    if let Some(field) = current_field(session, layer_id) {
        push_history(to, key, Snapshot { field, placement: placement_now });
    }
    editor.history.update(|value| *value += 1);
    apply_local(session, editor, layer_id, snapshot.field.clone());
    let reason = if redo { "redo" } else { "undo" };
    if snapshot.placement != placement_now {
        commit_with_placement(session, editor, layer_id, snapshot.field, snapshot.placement, reason);
    } else {
        commit(session, editor, layer_id, Some(snapshot.field), reason);
    }
}

/// Show `field` immediately with a browser-local revision; the server is not contacted.
fn apply_local(session: Session, editor: DeformationEditor, layer_id: u64, field: BSplineDisplacementV1) {
    let mut layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter_mut().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    // Knot indices mean nothing on another grid: a geometry change clears the selection.
    let regridded = layer.deformation.as_ref().is_none_or(|old| !same_geometry(&old.field, &field));
    if regridded
        && editor.selection.get_untracked().is_some_and(|(owner, _)| owner == layer.instance_id)
    {
        editor.selection.set(None);
        editor.pivot.set(None);
    }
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
    commit_edit(session, editor, layer_id, field, None, reason);
}

/// Commit a field and a rigid placement together (one atomic server commit and durable record).
/// The placement also goes through the scene mutation queue, which re-admits the layer in every
/// renderer; both carry the same pose, so their order does not matter.
fn commit_with_placement(
    session: Session,
    editor: DeformationEditor,
    layer_id: u64,
    field: BSplineDisplacementV1,
    placement: RigidPlacement,
    reason: &str,
) {
    session.set_image_placement(layer_id, placement, false);
    let Some(edit) = placement_edit(session, layer_id, placement) else {
        return;
    };
    commit_edit(session, editor, layer_id, Some(field), Some(edit), reason);
}

fn placement_edit(
    session: Session,
    layer_id: u64,
    placement: RigidPlacement,
) -> Option<ImageInstancePlacementEdit> {
    let source_revision = session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.layer_id == layer_id)
            .map(|layer| layer.source_revision.clone())
    })?;
    Some(ImageInstancePlacementEdit {
        placement,
        source_revision,
        physical_unit: session.resources.workspace().spatial_units.get_untracked()[0]
            .clone()
            .unwrap_or_default(),
    })
}

fn commit_edit(
    session: Session,
    editor: DeformationEditor,
    layer_id: u64,
    field: Option<BSplineDisplacementV1>,
    placement: Option<ImageInstancePlacementEdit>,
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
        placement,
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
    step_history(session, layer_id, false);
}

pub(in crate::app) fn redo(session: Session, layer_id: u64) {
    step_history(session, layer_id, true);
}

/// Give a plain image layer a zero displacement field over its own extent (the two in-plane
/// axes x and y; about six knot intervals along the longer side, plus a spare knot outside each
/// edge so the whole layer is editable). The shape is unchanged until a knot is moved.
pub(in crate::app) fn add_field(session: Session, layer_id: u64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    let Some(storage) = layer.storage.as_ref() else {
        session.fail("This image's size is unknown; a displacement field cannot be added");
        return;
    };
    // Field frame: the layer's own NGFF physical frame (voxel i centred at translation + i*scale).
    let transform = layer.source_transform;
    let count = [storage.level0_shape_zyx[2], storage.level0_shape_zyx[1]];
    let min: [f64; 2] = std::array::from_fn(|d| transform.translation[d] - 0.5 * transform.scale[d]);
    let max: [f64; 2] = std::array::from_fn(|d| min[d] + count[d] as f64 * transform.scale[d]);
    let longer = (max[0] - min[0]).max(max[1] - min[1]);
    if !(longer.is_finite() && longer > 0.0) {
        session.fail("This image has no spatial extent; a displacement field cannot be added");
        return;
    }
    let spacing = longer / 6.0;
    let field = BSplineDisplacementV1::zero_covering([0, 1], min, max, [spacing, spacing]);
    editor.target.set(Some(layer.instance_id.clone()));
    apply_local(session, editor, layer_id, field.clone());
    commit(session, editor, layer_id, Some(field), "add field");
}

/// Download the layer's current field (`bspline_displacement_v1` with provenance).
pub(in crate::app) fn download_field(session: Session, layer_id: u64) {
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    let file_name = format!("{}.bspline_displacement_v1.json", layer.instance_id);
    match export_document(layer)
        .ok_or_else(|| "no deformation".to_owned())
        .and_then(|text| download_text(&file_name, &text))
    {
        Ok(()) => session.shell.status("Deformation downloaded"),
        Err(message) => session.fail(message),
    }
}

/// "Refit rigid": move the least-squares rigid part of the displayed mapping into the layer's
/// placement and leave the residual in the field (`BSplineDisplacementV1::refit_rigid`, interior
/// knots only), preserving the mapping over the image's extent. One undoable step; the field
/// readout reports the largest change of the displayed mapping over the image.
pub(in crate::app) fn refit_rigid(session: Session, layer_id: u64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    if layer.layer_id == 0 || layer.instance_id == "primary" {
        session.fail("The reference image's placement is fixed; Refit rigid needs a placed layer");
        return;
    }
    let (Some(deformation), Some(storage)) = (layer.deformation.as_ref(), layer.storage.as_ref()) else {
        return;
    };
    let field = &deformation.field;
    let Ok(axes) = field.field_axes() else {
        return;
    };
    // The image's extent along the field axes, in the field's (NGFF physical) frame.
    let transform = layer.source_transform;
    let count = [storage.level0_shape_zyx[2], storage.level0_shape_zyx[1], storage.level0_shape_zyx[0]];
    let extent = |d: usize| {
        let low = transform.translation[d] - 0.5 * transform.scale[d];
        [low, low + count[d] as f64 * transform.scale[d]]
    };
    let region: Vec<[f64; 2]> = axes.iter().map(|axis| extent(*axis)).collect();
    let (residual, rotation, t, _, change) = field.refit_rigid3(&region);
    // Field slot d is world axis axes[d]; a two-axis field's rotation is about its missing axis.
    let mut slots: Vec<usize> = axes.clone();
    if let Some(missing) = (0..3).find(|axis| !axes.contains(axis)) {
        slots.push(missing);
    }
    let mut world = [[0.0; 3]; 3];
    let mut translation = [0.0; 3];
    for (p, wp) in slots.iter().enumerate() {
        translation[*wp] = t[p];
        for (q, wq) in slots.iter().enumerate() {
            world[*wp][*wq] = rotation[p][q];
        }
    }
    let q = matrix_quaternion(world);
    // A acts on the field frame (phys); placements act on phys + scale / 2.
    let half = transform.scale.map(|value| 0.5 * value);
    let rotated_half: [f64; 3] = std::array::from_fn(|r| (0..3).map(|c| world[r][c] * half[c]).sum::<f64>());
    let translation: [f64; 3] = std::array::from_fn(|d| translation[d] + half[d] - rotated_half[d]);
    let start = layer.canonical_placement();
    let placement = RigidPlacement::new(q, translation)
        .and_then(|rigid| rigid.inverse())
        .and_then(|inverse| inverse.then(start));
    let placement = match placement {
        Ok(placement) => placement,
        Err(error) => {
            session.fail(error);
            return;
        }
    };
    push_snapshot(session, editor, layer_id, Snapshot { field: field.clone(), placement: start });
    apply_local(session, editor, layer_id, residual.clone());
    commit_with_placement(session, editor, layer_id, residual, placement, "refit rigid");
    editor.refit_report.set(Some((layer.instance_id.clone(), change)));
}

/// Unit quaternion `[x, y, z, w]` of a rotation matrix (Shepperd's method).
fn matrix_quaternion(m: [[f64; 3]; 3]) -> [f64; 4] {
    let trace = m[0][0] + m[1][1] + m[2][2];
    let q = if trace > 0.0 {
        let s = 2.0 * (trace + 1.0).sqrt();
        [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, 0.25 * s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = 2.0 * (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt();
        [0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s]
    } else if m[1][1] > m[2][2] {
        let s = 2.0 * (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt();
        [(m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s]
    } else {
        let s = 2.0 * (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt();
        [(m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s, (m[1][0] - m[0][1]) / s]
    };
    let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-300);
    q.map(|v| v / norm)
}

/// A grid operation of the Deform tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum GridOp {
    /// Halve the knot spacing (exact).
    Refine,
    /// Double the knot spacing (least-squares fit; previewed).
    Coarsen,
    /// One more zero knot on every side (exact).
    Extend,
    /// One knot less on every side (previewed).
    Crop,
    /// A zero grid at half the spacing over the selected knots (exact).
    RefineRegion,
    /// Remove grid level `n` (previewed).
    RemoveLevel(usize),
    /// Refit grid level `n` into the edited grid (previewed).
    MergeLevel(usize),
}

impl GridOp {
    fn reason(self) -> &'static str {
        match self {
            Self::Refine => "refine x2",
            Self::Coarsen => "coarsen x2",
            Self::Extend => "extend grid",
            Self::Crop => "crop grid",
            Self::RefineRegion => "refine region",
            Self::RemoveLevel(_) => "remove level",
            Self::MergeLevel(_) => "merge level",
        }
    }

    pub(in crate::app) fn label(self) -> &'static str {
        match self {
            Self::Refine => "Refine ×2",
            Self::Coarsen => "Coarsen ×2",
            Self::Extend => "Extend",
            Self::Crop => "Crop",
            Self::RefineRegion => "Refine region",
            Self::RemoveLevel(_) => "Remove level",
            Self::MergeLevel(_) => "Merge level",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct PendingGrid {
    instance: String,
    op: GridOp,
    field: BSplineDisplacementV1,
    /// Largest change of the displacement, micrometres.
    pub(in crate::app) error: f64,
}

impl PendingGrid {
    pub(in crate::app) fn summary(&self) -> String {
        format!("{}: {}×{} knots, max |ΔD| = {:.2} µm", self.op.label(), self.field.nx(), self.field.ny(), self.error)
    }
}

/// Run a grid operation on the layer's field. Exact operations (refine, extend) are applied at
/// once; approximate ones (coarsen, crop) are previewed with their max |delta D| until Apply.
pub(in crate::app) fn grid_operation(session: Session, layer_id: u64, op: GridOp) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(field) = current_field(session, layer_id) else {
        return;
    };
    let Some(instance) = session.resources.workspace().layers.with_untracked(|layers| {
        layers.iter().find(|layer| layer.layer_id == layer_id).map(|layer| layer.instance_id.clone())
    }) else {
        return;
    };
    let (next, error) = match op {
        GridOp::RefineRegion => {
            let knots = editor
                .selection
                .get_untracked()
                .filter(|(owner, _)| *owner == instance)
                .map(|(_, knots)| knots)
                .unwrap_or_default();
            if knots.is_empty() {
                session.fail("Select the knots of the region to refine first");
                return;
            }
            let dims = field.dims();
            let positions: Vec<[f64; 3]> = knots.iter().map(|knot| field.knot_position3(*knot)).collect();
            let low: Vec<f64> = (0..dims).map(|d| positions.iter().map(|p| p[d]).fold(f64::INFINITY, f64::min)).collect();
            let high: Vec<f64> = (0..dims).map(|d| positions.iter().map(|p| p[d]).fold(f64::NEG_INFINITY, f64::max)).collect();
            match field.with_region_level(&low, &high) {
                // Edit the new fine grid right away: it becomes the base (the sum is unchanged).
                Ok(next) => match next.with_base_swapped(next.levels.len() - 1) {
                    Some(swapped) => (swapped, 0.0),
                    None => return,
                },
                Err(error) => {
                    session.fail(error);
                    return;
                }
            }
        }
        GridOp::RemoveLevel(index) => match field.without_level(index) {
            Some(result) => result,
            None => return,
        },
        GridOp::MergeLevel(index) => match field.with_level_merged(index) {
            Some(result) => result,
            None => return,
        },
        GridOp::Refine => (field.refined(), 0.0),
        GridOp::Extend => (field.extended(1), 0.0),
        GridOp::Coarsen => field.coarsened(),
        GridOp::Crop => match field.cropped(1) {
            Some(cropped) => {
                let error = field.max_difference(&cropped);
                (cropped, error)
            }
            None => {
                session.fail("The grid is too small to crop");
                return;
            }
        },
    };
    if let Err(error) = next.validate() {
        session.fail(format!("{}: {error}", op.label()));
        return;
    }
    let pending = PendingGrid { instance, op, field: next, error };
    if matches!(op, GridOp::Refine | GridOp::Extend | GridOp::RefineRegion) {
        apply_grid(session, editor, layer_id, pending);
    } else {
        editor.pending.set(Some(pending));
    }
}

/// Give a two-axis field a third axis (normally z) over the image's extent along it: the grid is
/// copied to every knot layer, which is exact over the image, and the new component is zero. The
/// spacing gives about two intervals across the image (at least one voxel, at most the in-plane
/// spacing).
pub(in crate::app) fn add_axis(session: Session, layer_id: u64) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    let (Some(deformation), Some(storage)) = (layer.deformation.as_ref(), layer.storage.as_ref()) else {
        return;
    };
    let field = &deformation.field;
    let Ok(axes) = field.axis_indices() else {
        session.fail("The field already has three axes");
        return;
    };
    let Some(axis) = (0..3).find(|axis| !axes.contains(axis)) else {
        return;
    };
    let transform = layer.source_transform;
    let count = [storage.level0_shape_zyx[2], storage.level0_shape_zyx[1], storage.level0_shape_zyx[0]][axis];
    let min = transform.translation[axis] - 0.5 * transform.scale[axis];
    let max = min + count as f64 * transform.scale[axis];
    let in_plane = field.spacing_um[0].min(field.spacing_um[1]);
    let spacing = (0.5 * (max - min)).max(transform.scale[axis]).min(in_plane);
    let next = match field.with_added_axis(axis, min, max, spacing) {
        Ok(next) => next,
        Err(error) => {
            session.fail(error);
            return;
        }
    };
    if let Err(error) = next.validate() {
        session.fail(error);
        return;
    }
    editor.selection.set(None);
    editor.pivot.set(None);
    push_undo(session, editor, layer_id, field.clone());
    apply_local(session, editor, layer_id, next.clone());
    commit(session, editor, layer_id, Some(next), "add axis");
}

/// Name of the axis "Add axis" would add to the active field (`None` for three-axis fields).
pub(in crate::app) fn missing_axis(session: Session, instance: &str) -> Option<&'static str> {
    session.resources.workspace().layers.with(|layers| {
        let field = &layers.iter().find(|layer| layer.instance_id == instance)?.deformation.as_ref()?.field;
        let axes = field.axis_indices().ok()?;
        (0..3).find(|axis| !axes.contains(axis)).map(|axis| ["x", "y", "z"][axis])
    })
}

/// Make grid level `index` the edited grid: it is swapped into the base position locally (the
/// sum, and so the displayed mapping, is unchanged; the order is saved with the next edit).
pub(in crate::app) fn edit_level(session: Session, layer_id: u64, index: usize) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(field) = current_field(session, layer_id) else {
        return;
    };
    if let Some(swapped) = field.with_base_swapped(index) {
        editor.selection.set(None);
        editor.pivot.set(None);
        apply_local(session, editor, layer_id, swapped);
    }
}

/// Summaries of the grids of `instance`'s field: the edited grid first, then the levels.
pub(in crate::app) fn grid_levels(session: Session, instance: &str) -> Vec<String> {
    session.resources.workspace().layers.with(|layers| {
        let Some(field) = layers
            .iter()
            .find(|layer| layer.instance_id == instance)
            .and_then(|layer| layer.deformation.as_ref())
            .map(|deformation| &deformation.field)
        else {
            return Vec::new();
        };
        let describe = |grid: &BSplineDisplacementV1| {
            let counts = grid.counts();
            let [a, b, c] = grid.base_only().max_abs_control3();
            format!(
                "{} knots at {} µm, max |c| {:.0} µm",
                (0..grid.dims()).map(|d| counts[d].to_string()).collect::<Vec<_>>().join("×"),
                grid.spacing_um.iter().map(|s| format!("{s:.0}")).collect::<Vec<_>>().join("×"),
                a.max(b).max(c)
            )
        };
        std::iter::once(field.base_only())
            .chain((0..field.levels.len()).filter_map(|index| field.level_only(index)))
            .map(|grid| describe(&grid))
            .collect()
    })
}

/// The previewed grid change of `instance`, if any (reactive).
pub(in crate::app) fn pending_grid(editor: DeformationEditor, instance: &str) -> Option<PendingGrid> {
    editor.pending.get().filter(|pending| pending.instance == instance)
}

/// Apply (`true`) or discard the previewed grid change of the layer.
pub(in crate::app) fn resolve_pending_grid(session: Session, layer_id: u64, apply: bool) {
    let Some(editor) = use_context::<DeformationEditor>() else {
        return;
    };
    let Some(pending) = editor.pending.get_untracked() else {
        return;
    };
    editor.pending.set(None);
    if apply {
        apply_grid(session, editor, layer_id, pending);
    }
}

fn apply_grid(session: Session, editor: DeformationEditor, layer_id: u64, pending: PendingGrid) {
    let Some(field) = current_field(session, layer_id) else {
        return;
    };
    // Knot indices change with the grid: the selection and a custom pivot no longer apply.
    editor.selection.set(None);
    editor.pivot.set(None);
    editor.limited.set(None);
    editor.pending.set(None);
    push_undo(session, editor, layer_id, field);
    apply_local(session, editor, layer_id, pending.field.clone());
    commit(session, editor, layer_id, Some(pending.field), pending.op.reason());
}

/// Max change of the displayed mapping from the latest Refit rigid of `instance` (reactive).
pub(in crate::app) fn refit_report(editor: DeformationEditor, instance: &str) -> Option<f64> {
    editor
        .refit_report
        .get()
        .filter(|(owner, _)| owner == instance)
        .map(|(_, change)| change)
}

/// Download the layer's field and its canonical rigid placement in one JSON document:
/// `{"field": <bspline_displacement_v1 with provenance>, "placement": RigidPlacement}`.
pub(in crate::app) fn download_field_with_placement(session: Session, layer_id: u64) {
    let layers = session.resources.workspace().layers.get_untracked();
    let Some(layer) = layers.iter().find(|layer| layer.layer_id == layer_id) else {
        return;
    };
    let file_name = format!("{}.field_and_placement.json", layer.instance_id);
    let document = export_document(layer)
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|field| {
            serde_json::to_string_pretty(&serde_json::json!({
                "field": field,
                "placement": layer.canonical_placement(),
            }))
            .ok()
        });
    match document
        .ok_or_else(|| "no deformation".to_owned())
        .and_then(|text| download_text(&file_name, &text))
    {
        Ok(()) => session.shell.status("Deformation and placement downloaded"),
        Err(message) => session.fail(message),
    }
}

/// The current workspace layer id of an image instance.
pub(in crate::app) fn current_layer_id(session: Session, instance_id: &str) -> Option<u64> {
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
    let mut zero = field;
    zero.ctrl_um.values_mut().fill(0.0);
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
            "placement": layer.canonical_placement(),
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

/// One-line field summary for a layer card; the tools live in the Deform ribbon tab.
#[component]
pub(in crate::app) fn DeformationControls(layer: LayerChannelSummary) -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(editor) = use_context::<DeformationEditor>() else {
        return ().into_any();
    };
    let instance_id = StoredValue::new(layer.instance_id.clone());
    view! {
        <div class="deformation-summary hint">
            {move || field_status(session, editor, &instance_id.get_value()).map(|status| status.into_view())}
            " "
            <button class="plain-button" title="Edit this layer's displacement in the Deform ribbon tab"
                on:click=move |_| {
                    editor.set_target(Some(instance_id.get_value()));
                    editor.request_open();
                }>"Open Deform tab"</button>
        </div>
    }
    .into_any()
}

/// Live status of one instance's field: grid, spacing, max |c|, fold bound, clamp or excess.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct FieldStatus {
    pub(in crate::app) grid: String,
    pub(in crate::app) fold_bound: f64,
    pub(in crate::app) exceeds: bool,
    /// Fraction of the latest motion the fold limit allowed, when it was limited.
    pub(in crate::app) clamped: Option<f64>,
    pub(in crate::app) unsaved: bool,
    pub(in crate::app) origin: String,
}

pub(in crate::app) fn field_status(
    session: Session,
    editor: DeformationEditor,
    instance_id: &str,
) -> Option<FieldStatus> {
    // The latest motion's limit belongs to the layer whose knots are selected.
    let clamped = editor
        .limited
        .get()
        .filter(|_| editor.selection.with(|selection| selection.as_ref().is_some_and(|(owner, _)| owner == instance_id)));
    session.resources.workspace().layers.with(|layers| {
        let deformation = layers
            .iter()
            .find(|layer| layer.instance_id == instance_id)?
            .deformation
            .as_ref()?;
        let field = &deformation.field;
        let [max_a, max_b, max_c] = field.max_abs_control3();
        let counts = field.counts();
        let dims = field.dims();
        let join = |values: Vec<String>| values.join("×");
        Some(FieldStatus {
            grid: format!(
                "B-spline {} knots ({}), {} µm, max |c| {:.0} µm",
                join((0..dims).map(|d| counts[d].to_string()).collect()),
                if field.levels.is_empty() { field.axes.join("") } else { format!("{} + {} level(s)", field.axes.join(""), field.levels.len()) },
                join(field.spacing_um.iter().map(|s| format!("{s:.0}")).collect()),
                max_a.max(max_b).max(max_c),
            ),
            fold_bound: field.max_jacobian_entry(),
            exceeds: field.exceeds_fold_limit(),
            clamped,
            unsaved: deformation.revision >= LOCAL_REVISION_BASE,
            origin: deformation.origin.clone(),
        })
    })
}

impl FieldStatus {
    /// Short ribbon form; the full text is the tooltip.
    pub(in crate::app) fn into_compact_view(self) -> AnyView {
        let title = format!(
            "{} ({}{}); fold bound {:.3} (edit limit {BSPLINE_MAX_JACOBIAN_ENTRY})",
            self.grid, self.origin, if self.unsaved { ", unsaved" } else { "" }, self.fold_bound
        );
        view! {
            <span class="deformation-fold" title=title>
                {format!("{}; fold {:.3} / {BSPLINE_MAX_JACOBIAN_ENTRY}", self.grid.trim_start_matches("B-spline "), self.fold_bound)}
                {self.exceeds.then(|| view! {
                    <span class="error deformation-exceeds">" exceeds the fold limit (as loaded)"</span>
                })}
                {self.clamped.map(|fraction| view! {
                    <span class="deformation-clamped" style="color:#e8a33d">{format!(" motion clamped at {:.0}% (fold limit)", 100.0 * fraction)}</span>
                })}
            </span>
        }
        .into_any()
    }

    pub(in crate::app) fn into_view(self) -> AnyView {
        view! {
            <span class="deformation-fold" title=format!(
                "Largest neighbour coefficient difference over the knot spacing; it bounds every \
                 Jacobian entry. Edits stop at {BSPLINE_MAX_JACOBIAN_ENTRY} so the field cannot fold.")>
                {format!("{} ({}{}); fold bound {:.3} (edit limit {BSPLINE_MAX_JACOBIAN_ENTRY})",
                    self.grid, self.origin, if self.unsaved { ", unsaved" } else { "" }, self.fold_bound)}
                {self.exceeds.then(|| view! {
                    <span class="error deformation-exceeds">" exceeds the fold limit (as loaded)"</span>
                })}
                {self.clamped.map(|fraction| view! {
                    <span class="deformation-clamped" style="color:#e8a33d">{format!(" motion clamped at {:.0}% (fold limit)", 100.0 * fraction)}</span>
                })}
            </span>
        }
        .into_any()
    }
}
