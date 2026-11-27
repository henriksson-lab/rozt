//! Interactive rigid pose editing of one image layer in the 2D panes.
//!
//! "Select for transform" (pane right-click menu, or Arm in the Deform tab) arms one
//! non-reference layer. While armed, every 2D pane whose slice holds the pivot (or, without a
//! pivot, at the layer centre projected into the pane) shows a gizmo of fixed screen size:
//! - drag the centre disc: translate in the pane's plane;
//! - drag an axis arrow: translate along that axis only;
//! - drag the ring: rotate about the pivot, around the pane normal (angle shown);
//! - drag the small square: move the pivot without moving the image.
//! No modifier is needed (Shift makes a drag ten times finer). Keys: arrows translate one
//! reference voxel of the active pane's plane (Shift: 10), `,` / `.` rotate -/+0.5 degrees
//! (Shift: 2), Esc disarms. Plain drag elsewhere still pans.
//!
//! Gizmo drags preview on the GPU only (`plane_gl_renderer::LayerPreview`): the layer's resident
//! tiles are re-placed exactly where the pose change keeps a pane's plane, and dimmed where it
//! does not, with no layer, scene or network change. Release applies the pose locally and
//! commits it once (one undo step); key nudges apply locally and commit once per burst.
use crate::app::application::session::Session;
use crate::app::features::annotations::placement::effective_placement;
use leptos::prelude::*;
use newvolim_protocol::{LayerChannelSummary, OrthogonalPlane as Plane, RigidPlacement};
use wasm_bindgen::prelude::*;

/// Quiet time after the last key nudge before the burst is committed as one undo step.
const NUDGE_COMMIT_MS: u32 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum PoseDragMode {
    /// Free translation in the pane's plane.
    Translate,
    /// Rotation about the pivot around the pane normal.
    Rotate,
    /// Move the pivot in the pane's plane; the image stays.
    Pivot,
}

#[derive(Clone, Copy)]
struct PoseDrag {
    pointer_id: i32,
    pane: u8,
    plane: Plane,
    mode: PoseDragMode,
    start_world: [f64; 3],
    pivot: [f64; 3],
    /// The world transform `G` applied so far: every armed layer's pose becomes `start.then(G)`.
    delta: RigidPlacement,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct PoseTool {
    /// Instance armed for interactive transform (the first of the armed set).
    target: RwSignal<Option<String>>,
    /// Further armed instances, transformed together with `target` as one rigid body.
    extra: RwSignal<Vec<String>>,
    /// Pivot of a multi-layer set, in the first layer's frame (it moves with the set);
    /// `None`: the centroid of the armed layers.
    group_pivot: RwSignal<Option<[f64; 3]>>,
    /// Start poses of the armed layers for the drag in progress.
    drag_starts: StoredValue<Vec<(u64, RigidPlacement)>>,
    /// Pivots per image instance, in that layer's own frame (the frame its canonical placement
    /// maps to dataset physical), so a pivot moves with its image on every translation and
    /// rotation, and undo/redo of the pose restores it. A layer without one rotates about its
    /// own centre.
    pivots: RwSignal<PivotBook>,
    session: Session,
    drag: StoredValue<Option<PoseDrag>>,
    /// Placement before an uncommitted burst of key nudges, and the burst generation.
    nudge_base: StoredValue<Option<Vec<(u64, RigidPlacement)>>>,
    nudge_generation: StoredValue<u64>,
    /// Live readout of the drag in progress: (pane slot, text).
    readout: RwSignal<Option<(u8, String)>>,
    /// Mode of the drag in progress (for handle highlighting).
    active_mode: RwSignal<Option<(u8, PoseDragMode)>>,
    /// Pivot while its square handle is dragged (dataset physical): drawn by the gizmos only;
    /// the per-layer pivot is written once at release, so a pivot drag touches nothing else.
    live_pivot: RwSignal<Option<[f64; 3]>>,
    /// Gizmo part under the pointer: (pane slot, part).
    hover: RwSignal<Option<(u8, crate::app::features::plane_gizmo::GizmoPart)>>,
}

impl PoseTool {
    pub(in crate::app) fn provide(session: Session) -> Self {
        let tool = Self {
            session,
            target: RwSignal::new(None),
            extra: RwSignal::new(Vec::new()),
            group_pivot: RwSignal::new(None),
            drag_starts: StoredValue::new(Vec::new()),
            pivots: RwSignal::new(PivotBook::default()),
            drag: StoredValue::new(None),
            nudge_base: StoredValue::new(None),
            nudge_generation: StoredValue::new(0),
            readout: RwSignal::new(None),
            active_mode: RwSignal::new(None),
            hover: RwSignal::new(None),
            live_pivot: RwSignal::new(None),
        };
        // A release the panes never saw (pointer up outside the window, focus lost while the
        // main thread was busy) must still end the drag, or a later pan would continue it.
        let blur = window_event_listener(leptos::ev::blur, move |_| tool.end_any(session));
        std::mem::forget(blur);
        provide_context(tool);
        tool
    }

    pub(in crate::app) fn target(self) -> ReadSignal<Option<String>> {
        self.target.read_only()
    }

    pub(in crate::app) fn readout(self) -> ReadSignal<Option<(u8, String)>> {
        self.readout.read_only()
    }

    pub(in crate::app) fn active_mode(self) -> ReadSignal<Option<(u8, PoseDragMode)>> {
        self.active_mode.read_only()
    }

    pub(in crate::app) fn hover(self) -> ReadSignal<Option<(u8, crate::app::features::plane_gizmo::GizmoPart)>> {
        self.hover.read_only()
    }

    pub(in crate::app) fn set_hover(self, hover: Option<(u8, crate::app::features::plane_gizmo::GizmoPart)>) {
        if self.hover.get_untracked() != hover {
            self.hover.set(hover);
        }
    }

    /// End any drag in progress (committing a pose change as one undo step).
    pub(in crate::app) fn end_any(self, session: Session) {
        if let Some(drag) = self.drag.get_value() {
            end_drag(session, self, drag.pointer_id);
        }
    }

    pub(in crate::app) fn is_armed(self) -> bool {
        self.target.get_untracked().is_some()
    }

    /// The explicit pivot of `instance` in dataset physical coordinates, at the layer's current
    /// pose (tracked).
    pub(in crate::app) fn pivot_of(self, instance: &str) -> Option<[f64; 3]> {
        let local = self.pivots.with(|book| book.get(instance))?;
        let pose = self.session.resources.workspace().layers.with(|layers| {
            layers.iter().find(|layer| layer.instance_id == instance).map(effective_placement)
        })?;
        Some(pose.transform_point(local))
    }

    pub(in crate::app) fn pivot_of_untracked(self, instance: &str) -> Option<[f64; 3]> {
        untrack(|| self.pivot_of(instance))
    }

    /// Set (or clear) the pivot of `instance`, given in dataset physical coordinates: it is
    /// stored in the layer's own frame at its current pose.
    pub(in crate::app) fn set_pivot_of(self, instance: &str, pivot: Option<[f64; 3]>) {
        let local = pivot.and_then(|world| {
            let pose = self.session.resources.workspace().layers.with_untracked(|layers| {
                layers.iter().find(|layer| layer.instance_id == instance).map(effective_placement)
            })?;
            Some(pose.inverse_point(world))
        });
        self.pivots.update(|book| book.set(instance, local));
    }

    /// The armed instances, first one first (tracked).
    pub(in crate::app) fn members(self) -> Vec<String> {
        self.target
            .get()
            .into_iter()
            .chain(self.extra.get())
            .collect()
    }

    pub(in crate::app) fn members_untracked(self) -> Vec<String> {
        untrack(|| self.members())
    }

    /// The armed layers (never the reference image).
    fn member_layers(self, session: Session) -> Vec<LayerChannelSummary> {
        self.members_untracked()
            .iter()
            .filter_map(|instance| layer_by_instance(session, instance))
            .filter(|layer| layer.layer_id != 0)
            .collect()
    }

    /// The explicit pivot of the armed set in dataset physical coordinates (tracked): the
    /// group pivot of a multi-layer set, else the single layer's own pivot.
    pub(in crate::app) fn armed_pivot(self) -> Option<[f64; 3]> {
        let target = self.target.get()?;
        if self.extra.with(Vec::is_empty) {
            return self.pivot_of(&target);
        }
        let local = self.group_pivot.get()?;
        let pose = self.session.resources.workspace().layers.with(|layers| {
            layers.iter().find(|layer| layer.instance_id == target).map(effective_placement)
        })?;
        Some(pose.transform_point(local))
    }

    /// The armed set's rotation centre without a pivot: the centroid of the layer centres.
    fn default_pivot(self, session: Session) -> Option<[f64; 3]> {
        let members = self.members();
        let centres = session.resources.workspace().layers.with(|layers| {
            members
                .iter()
                .filter_map(|instance| layers.iter().find(|layer| layer.instance_id == *instance))
                .map(layer_centre)
                .collect::<Vec<_>>()
        });
        (!centres.is_empty()).then(|| {
            std::array::from_fn(|d| centres.iter().map(|c| c[d]).sum::<f64>() / centres.len() as f64)
        })
    }

    /// Set (or clear) the pivot of the armed set. Returns false when nothing is armed.
    pub(in crate::app) fn set_armed_pivot(self, pivot: Option<[f64; 3]>) -> bool {
        let Some(instance) = self.target.get_untracked() else {
            return false;
        };
        if self.extra.with_untracked(Vec::is_empty) {
            self.set_pivot_of(&instance, pivot);
        } else {
            let local = pivot.and_then(|world| {
                let pose = self.session.resources.workspace().layers.with_untracked(|layers| {
                    layers.iter().find(|layer| layer.instance_id == instance).map(effective_placement)
                })?;
                Some(pose.inverse_point(world))
            });
            self.group_pivot.set(local);
        }
        true
    }

    /// Drop transient state before the armed set changes.
    fn reset_transient(self, session: Session) {
        // A key burst is committed onto its own layers; drag, preview, readout and hover state
        // are dropped. Per-layer pivots stay; a group pivot belongs to its set.
        self.flush_nudges(session);
        self.drag.set_value(None);
        self.live_pivot.set(None);
        self.readout.set(None);
        self.active_mode.set(None);
        self.hover.set(None);
        self.group_pivot.set(None);
    }

    /// Arm exactly `instance` (or disarm with `None`). The reference image cannot be armed.
    pub(in crate::app) fn arm(self, session: Session, instance: Option<String>) {
        if let Some(instance) = instance.as_deref() {
            if layer_by_instance(session, instance).is_none_or(|layer| layer.layer_id == 0) {
                session.fail("The reference image is fixed; choose another image to transform");
                return;
            }
        }
        self.reset_transient(session);
        self.extra.set(Vec::new());
        self.target.set(instance);
    }

    /// Add `instance` to the armed set, or remove it when it is already armed.
    pub(in crate::app) fn toggle_member(self, session: Session, instance: String) {
        if layer_by_instance(session, &instance).is_none_or(|layer| layer.layer_id == 0) {
            session.fail("The reference image is fixed; choose another image to transform");
            return;
        }
        let Some(target) = self.target.get_untracked() else {
            self.arm(session, Some(instance));
            return;
        };
        self.reset_transient(session);
        if target == instance {
            let mut extra = self.extra.get_untracked();
            if extra.is_empty() {
                self.target.set(None);
            } else {
                self.target.set(Some(extra.remove(0)));
                self.extra.set(extra);
            }
        } else if self.extra.with_untracked(|extra| extra.contains(&instance)) {
            self.extra.update(|extra| extra.retain(|value| *value != instance));
        } else {
            self.extra.update(|extra| extra.push(instance));
        }
    }

    pub(in crate::app) fn is_member(self, instance: &str) -> bool {
        self.target.with(|target| target.as_deref() == Some(instance))
            || self.extra.with(|extra| extra.iter().any(|value| value == instance))
    }

    fn armed_layer(self, session: Session) -> Option<LayerChannelSummary> {
        let instance = self.target.get_untracked()?;
        layer_by_instance(session, &instance).filter(|layer| layer.layer_id != 0)
    }
}

fn layer_by_instance(session: Session, instance: &str) -> Option<LayerChannelSummary> {
    session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.instance_id == instance)
            .cloned()
    })
}

fn reference_layer(session: Session) -> Option<LayerChannelSummary> {
    session.resources.workspace().layers.with_untracked(|layers| {
        layers
            .iter()
            .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
            .or_else(|| layers.first())
            .cloned()
    })
}

/// Reference voxel coordinates (pane coordinates, continuous) to scene world.
pub(in crate::app) fn voxel_to_world(session: Session, voxel: [f64; 3]) -> Option<[f64; 3]> {
    Some(reference_layer(session)?.transform.voxel_to_world(voxel))
}

/// Scene world to reference voxel coordinates.
pub(in crate::app) fn world_to_voxel(session: Session, world: [f64; 3]) -> Option<[f64; 3]> {
    Some(reference_layer(session)?.transform.world_to_voxel(world))
}

/// Centre of a layer's image domain in scene world.
pub(in crate::app) fn layer_centre(layer: &LayerChannelSummary) -> [f64; 3] {
    let shape = layer
        .storage
        .as_ref()
        .map(|s| s.level0_shape_zyx)
        .unwrap_or([1; 3]);
    layer.transform.voxel_to_world([
        shape[2] as f64 / 2.,
        shape[1] as f64 / 2.,
        shape[0] as f64 / 2.,
    ])
}

fn pivot_for(tool: PoseTool, layer: &LayerChannelSummary) -> [f64; 3] {
    tool.pivot_of_untracked(&layer.instance_id)
        .unwrap_or_else(|| layer_centre(layer))
}

use crate::pose_pivots::PivotBook;

/// Sign of a positive (h -> v) in-plane rotation about the world cut axis (right-handed).
fn normal_sign(plane: Plane) -> f64 {
    let (h, v, c) = plane.axes();
    let mut e = [[0.0; 3]; 2];
    e[0][h] = 1.;
    e[1][v] = 1.;
    let cross = [
        e[0][1] * e[1][2] - e[0][2] * e[1][1],
        e[0][2] * e[1][0] - e[0][0] * e[1][2],
        e[0][0] * e[1][1] - e[0][1] * e[1][0],
    ];
    cross[c]
}

fn axis_rotation(axis: usize, radians: f64) -> [f64; 4] {
    let half = radians / 2.;
    let mut q = [0., 0., 0., half.cos()];
    q[axis] = half.sin();
    q
}

/// Rotate `pose` by `degrees` about the pane normal of `plane`, about `pivot`. Positive turns
/// the pane's horizontal axis towards its vertical axis (clockwise on screen).
fn rotated(pose: RigidPlacement, plane: Plane, degrees: f64, pivot: [f64; 3]) -> Result<RigidPlacement, String> {
    let (_, _, c) = plane.axes();
    pose.rotate_about(axis_rotation(c, normal_sign(plane) * degrees.to_radians()), pivot)
}

fn translated(pose: RigidPlacement, delta: [f64; 3]) -> Result<RigidPlacement, String> {
    RigidPlacement::new(
        pose.rotation_xyzw,
        std::array::from_fn(|d| pose.translation_xyz[d] + delta[d]),
    )
}

/// The layer with `pose` as its canonical placement (the server's representation after a
/// placement edit: authored origin, then the rigid placement).
fn with_pose(layer: &LayerChannelSummary, pose: RigidPlacement) -> LayerChannelSummary {
    let mut layer = layer.clone();
    layer.transform.translation = layer.source_transform.translation;
    layer.transform.placement = pose;
    layer
}

/// Show `poses` locally in one layer update (no server round trip).
fn apply_local_many(session: Session, poses: &[(u64, RigidPlacement)]) {
    let mut layers = session.resources.workspace().layers.get_untracked();
    let mut changed = false;
    for &(layer_id, pose) in poses {
        if let Some(slot) = layers.iter_mut().find(|layer| layer.layer_id == layer_id) {
            if effective_placement(slot) != pose {
                *slot = with_pose(slot, pose);
                changed = true;
            }
        }
    }
    if changed {
        session.resources.workspace().image_layers_loaded(layers);
    }
}

/// Commit `(layer, start, next)` poses as one undo step: a single layer through its own
/// placement history, several layers as one group entry of the app history.
fn commit_poses(session: Session, poses: &[(u64, RigidPlacement, RigidPlacement)]) {
    let poses = poses.iter().filter(|(_, start, next)| start != next).copied().collect::<Vec<_>>();
    if poses.is_empty() {
        return;
    }
    apply_local_many(session, &poses.iter().map(|&(id, _, next)| (id, next)).collect::<Vec<_>>());
    if let [(layer_id, start, next)] = poses[..] {
        session.set_image_placement_since(layer_id, next, Some(Some(start)));
        return;
    }
    let mut members = Vec::new();
    for &(layer_id, start, next) in &poses {
        let Some(layer) = session.resources.workspace().layers.with_untracked(|layers| {
            layers.iter().find(|layer| layer.layer_id == layer_id).cloned()
        }) else {
            continue;
        };
        let key = session.placement_key(&layer.instance_id);
        let placement = session.resources.placement();
        placement.apply(crate::app::services::placement_store::PlacementCommand::RememberPlacement {
            key: key.clone(),
            placement: start,
        });
        placement.apply(crate::app::services::placement_store::PlacementCommand::RedoCleared {
            key: key.clone(),
        });
        members.push((key, layer.instance_id.clone()));
        session.set_image_placement_since(layer_id, next, None);
    }
    let label = format!("Place {} images", members.len());
    crate::app::services::app_history::record(
        crate::app::services::app_history::HistoryFeature::PlacementGroup { members },
        label,
    );
}

/// Current poses of the armed layers.
fn member_poses(tool: PoseTool, session: Session) -> Vec<(u64, RigidPlacement)> {
    tool.member_layers(session)
        .iter()
        .map(|layer| (layer.layer_id, effective_placement(layer)))
        .collect()
}

/// Where the gizmo of `plane` at `cut` sits: in-plane reference voxel coordinates of the
/// effective pivot, and whether the full gizmo applies there (an explicit pivot on this slice,
/// or no explicit pivot: the layer centre projected into the pane). `None` when no layer is
/// armed.
/// The active pane (the last one pressed or right-clicked) always shows the full gizmo, so an
/// armed layer is never left without one.
pub(in crate::app) fn gizmo_anchor(session: Session, tool: PoseTool, plane: Plane, cut: u32, active: bool) -> Option<([f64; 2], bool)> {
    let instance = tool.target.get()?;
    session.resources.workspace().layers.with(|layers| {
        layers
            .iter()
            .any(|layer| layer.instance_id == instance && layer.layer_id != 0)
    }).then_some(())?;
    let (h, v, c) = plane.axes();
    if let Some(live) = tool.live_pivot.get() {
        let voxel = world_to_voxel(session, live)?;
        return Some(([voxel[h], voxel[v]], true));
    }
    match tool.armed_pivot() {
        Some(pivot) => {
            let voxel = world_to_voxel(session, pivot)?;
            Some(([voxel[h], voxel[v]], active || voxel[c].floor() == f64::from(cut)))
        }
        None => {
            let voxel = world_to_voxel(session, tool.default_pivot(session)?)?;
            Some(([voxel[h], voxel[v]], true))
        }
    }
}

/// The pivot a drag in `plane` at `cut` uses: the explicit pivot of the armed set, or its
/// default centre projected onto the pane's slice.
fn effective_pivot(session: Session, tool: PoseTool, plane: Plane, cut: u32) -> Option<[f64; 3]> {
    if let Some(pivot) = untrack(|| tool.armed_pivot()) {
        return Some(pivot);
    }
    let mut voxel = world_to_voxel(session, untrack(|| tool.default_pivot(session))?)?;
    voxel[plane.axes().2] = f64::from(cut) + 0.5;
    voxel_to_world(session, voxel)
}

/// The armed set's rotation centre for key nudges (explicit pivot, else the default centre).
fn armed_pivot_world(session: Session, tool: PoseTool) -> Option<[f64; 3]> {
    untrack(|| tool.armed_pivot().or_else(|| tool.default_pivot(session)))
}

/// Start a gizmo drag on the armed layer. Returns true when a drag started.
pub(in crate::app) fn begin_drag(
    session: Session,
    tool: PoseTool,
    pane: u8,
    plane: Plane,
    cut: u32,
    at_voxel: [f64; 3],
    pointer_id: i32,
    mode: PoseDragMode,
) -> bool {
    if tool.armed_layer(session).is_none() {
        return false;
    }
    if session.readonly() && mode != PoseDragMode::Pivot {
        return false;
    }
    let (Some(start_world), Some(pivot)) = (
        voxel_to_world(session, at_voxel),
        effective_pivot(session, tool, plane, cut),
    ) else {
        return false;
    };
    tool.flush_nudges(session);
    tool.drag_starts.set_value(member_poses(tool, session));
    tool.drag.set_value(Some(PoseDrag {
        pointer_id,
        pane,
        plane,
        mode,
        start_world,
        pivot,
        delta: RigidPlacement::IDENTITY,
    }));
    tool.active_mode.set(Some((pane, mode)));
    true
}

/// Continue a pose drag. Returns true when the event belongs to it.
pub(in crate::app) fn drag_to(session: Session, tool: PoseTool, at_voxel: [f64; 3], pointer_id: i32, fine: bool) -> bool {
    let Some(mut drag) = tool.drag.get_value().filter(|drag| drag.pointer_id == pointer_id) else {
        return false;
    };
    let Some(world) = voxel_to_world(session, at_voxel) else {
        return true;
    };
    let gain = if fine { 0.1 } else { 1.0 };
    let (h, v, _) = drag.plane.axes();
    let units = session.resources.workspace().spatial_units.get_untracked();
    let unit = match units[0].as_deref().unwrap_or("") {
        "micrometer" | "micrometre" | "um" | "µm" => "µm".to_owned(),
        other => other.to_owned(),
    };
    let axis_name = |axis: usize| ["x", "y", "z"][axis];
    let mut delta = [0.0; 3];
    if matches!(drag.mode, PoseDragMode::Translate | PoseDragMode::Pivot) {
        delta[h] = (world[h] - drag.start_world[h]) * gain;
    }
    if matches!(drag.mode, PoseDragMode::Translate | PoseDragMode::Pivot) {
        delta[v] = (world[v] - drag.start_world[v]) * gain;
    }
    let (next, readout) = match drag.mode {
        PoseDragMode::Pivot => {
            let pivot = std::array::from_fn(|d| drag.pivot[d] + delta[d]);
            tool.live_pivot.set(Some(pivot));
            return true;
        }
        PoseDragMode::Translate => (
            translated(RigidPlacement::IDENTITY, delta),
            format!(
                "Δ{} {:+.1} {unit}  Δ{} {:+.1} {unit}",
                axis_name(h),
                delta[h],
                axis_name(v),
                delta[v]
            ),
        ),
        PoseDragMode::Rotate => {
            let a = [drag.start_world[h] - drag.pivot[h], drag.start_world[v] - drag.pivot[v]];
            let b = [world[h] - drag.pivot[h], world[v] - drag.pivot[v]];
            if a[0].hypot(a[1]) < 1e-9 || b[0].hypot(b[1]) < 1e-9 {
                return true;
            }
            let degrees = (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]).to_degrees() * gain;
            (
                rotated(RigidPlacement::IDENTITY, drag.plane, degrees, drag.pivot),
                format!("{degrees:+.2}° about {}", axis_name(drag.plane.axes().2)),
            )
        }
    };
    if let Ok(next) = next {
        drag.delta = next;
        tool.drag.set_value(Some(drag));
        tool.readout.set(Some((drag.pane, readout)));
        // Live preview on the GPU only: the armed layers' resident tiles are re-placed (or
        // dimmed where the slice changes). No layer, scene or network change until release.
        if let Some(planes) = plane_previews(session, next) {
            crate::app::view::plane_gl_renderer::set_layer_preview(Some(
                crate::app::view::plane_gl_renderer::LayerPreview {
                    layer_ids: tool.drag_starts.with_value(|starts| starts.iter().map(|(id, _)| *id).collect()),
                    planes,
                    release_seq: None,
                    released_at: None,
                },
            ));
        }
        tool.live_pivot.set(Some(next.transform_point(drag.pivot)));
    }
    true
}

/// How each pane orientation can preview the pose change `start -> current` from resident
/// tiles: an exact 2D affine of pane (reference voxel) coordinates when the change maps the
/// pane's planes onto themselves, else stale.
fn plane_previews(
    session: Session,
    delta_pose: RigidPlacement,
) -> Option<[crate::app::view::plane_gl_renderer::PlanePreview; 3]> {
    use crate::app::view::plane_gl_renderer::PlanePreview;
    let reference = reference_layer(session)?.transform;
    let delta = |world: [f64; 3]| delta_pose.transform_point(world);
    let map = |voxel: [f64; 3]| reference.world_to_voxel(delta(reference.voxel_to_world(voxel)));
    let planes = [Plane::Xy, Plane::Xz, Plane::Yz].map(|plane| {
        let (h, v, c) = plane.axes();
        let point = |ph: f64, pv: f64, pc: f64| {
            let mut voxel = [0.0; 3];
            voxel[h] = ph;
            voxel[v] = pv;
            voxel[c] = pc;
            voxel
        };
        let samples = [
            point(0.0, 0.0, 0.0),
            point(1000.0, 0.0, 0.0),
            point(0.0, 1000.0, 0.0),
            point(0.0, 0.0, 1000.0),
        ];
        let mapped = samples.map(map);
        let keeps_plane = samples
            .iter()
            .zip(&mapped)
            .all(|(p, q)| (q[c] - p[c]).abs() < 1e-3);
        if !keeps_plane {
            return PlanePreview::Stale;
        }
        let o = [mapped[0][h], mapped[0][v]];
        let a = (mapped[1][h] - o[0]) / 1000.0;
        let c2 = (mapped[1][v] - o[1]) / 1000.0;
        let b = (mapped[2][h] - o[0]) / 1000.0;
        let d = (mapped[2][v] - o[1]) / 1000.0;
        PlanePreview::Exact([a, b, c2, d, o[0], o[1]])
    });
    Some(planes)
}

/// Finish a pose drag: commit it as one undo step. Returns true when the event belonged to it.
pub(in crate::app) fn end_drag(session: Session, tool: PoseTool, pointer_id: i32) -> bool {
    let Some(drag) = tool.drag.get_value().filter(|drag| drag.pointer_id == pointer_id) else {
        return false;
    };
    tool.drag.set_value(None);
    tool.readout.set(None);
    tool.active_mode.set(None);
    // The preview stays on each pane until it shows the committed pose.
    crate::app::view::plane_gl_renderer::release_layer_preview();
    if let Some(live) = tool.live_pivot.get_untracked() {
        tool.live_pivot.set(None);
        if drag.mode == PoseDragMode::Pivot {
            tool.set_armed_pivot(Some(live));
        }
    }
    if drag.mode != PoseDragMode::Pivot && drag.delta != RigidPlacement::IDENTITY {
        let poses = tool.drag_starts.with_value(|starts| {
            starts
                .iter()
                .filter_map(|&(id, start)| start.then(drag.delta).ok().map(|next| (id, start, next)))
                .collect::<Vec<_>>()
        });
        commit_poses(session, &poses);
    }
    tool.drag_starts.set_value(Vec::new());
    true
}

pub(in crate::app) fn dragging(tool: PoseTool) -> bool {
    tool.drag.with_value(Option::is_some)
}

impl PoseTool {
    /// Apply the world transform `delta` to every armed layer locally; commit the burst after
    /// a quiet period as one undo step.
    fn nudge(self, session: Session, delta: Result<RigidPlacement, String>) {
        let delta = match delta {
            Ok(delta) => delta,
            Err(message) => {
                session.fail(message);
                return;
            }
        };
        let poses = member_poses(self, session);
        if poses.is_empty() {
            return;
        }
        let ids = poses.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        if self.nudge_base.with_value(|base| {
            base.as_ref().is_none_or(|base| base.iter().map(|(id, _)| *id).collect::<Vec<_>>() != ids)
        }) {
            self.flush_nudges(session);
            self.nudge_base.set_value(Some(poses.clone()));
        }
        let next = poses
            .iter()
            .filter_map(|&(id, pose)| pose.then(delta).ok().map(|next| (id, next)))
            .collect::<Vec<_>>();
        apply_local_many(session, &next);
        self.nudge_generation.update_value(|g| *g = g.wrapping_add(1));
        let generation = self.nudge_generation.get_value();
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(NUDGE_COMMIT_MS).await;
            if self.nudge_generation.get_value() == generation {
                self.flush_nudges(session);
            }
        });
    }

    /// Commit an uncommitted burst of key nudges as one undo step.
    fn flush_nudges(self, session: Session) {
        let Some(base) = self.nudge_base.get_value() else {
            return;
        };
        self.nudge_base.set_value(None);
        let poses = session.resources.workspace().layers.with_untracked(|layers| {
            base.iter()
                .filter_map(|&(id, start)| {
                    layers
                        .iter()
                        .find(|layer| layer.layer_id == id)
                        .map(|layer| (id, start, effective_placement(layer)))
                })
                .collect::<Vec<_>>()
        });
        commit_poses(session, &poses);
    }
}

/// Keyboard nudges for the armed layer in the active pane's plane. Returns true when handled.
/// `tool` is passed in: window listeners run outside the component tree's context.
pub(in crate::app) fn handle_key(session: Session, tool: PoseTool, ev: &web_sys::KeyboardEvent) -> bool {
    if tool.target.get_untracked().is_none() || ev.ctrl_key() || ev.meta_key() || ev.alt_key() {
        return false;
    }
    if ev.key() == "Escape" {
        if session.scene_context().menu().get_untracked().is_some() {
            return false;
        }
        tool.arm(session, None);
        return true;
    }
    let slot = session.resources.presentation().active_pane().get_untracked();
    let Some(plane) = session
        .resources
        .presentation()
        .pane_slot_untracked(slot)
        .content
        .unwrap_or_else(|| crate::app::view::pane_slot_controls::default_slot_content(slot))
        .plane()
    else {
        return false;
    };
    let shift = ev.shift_key();
    let (h, v, _) = plane.axes();
    let spacing = session.resources.workspace().voxel_spacing.get_untracked();
    let step = if shift { 10.0 } else { 1.0 };
    let translate = |axis: usize, sign: f64| {
        let mut delta = [0.0; 3];
        delta[axis] = sign * step * spacing[axis];
        tool.nudge(session, translated(RigidPlacement::IDENTITY, delta));
    };
    let rotate = |sign: f64| {
        let degrees = sign * if shift { 2.0 } else { 0.5 };
        if let Some(pivot) = armed_pivot_world(session, tool) {
            tool.nudge(session, rotated(RigidPlacement::IDENTITY, plane, degrees, pivot));
        }
    };
    match ev.key().as_str() {
        "ArrowLeft" => translate(h, -1.),
        "ArrowRight" => translate(h, 1.),
        "ArrowUp" => translate(v, -1.),
        "ArrowDown" => translate(v, 1.),
        "," | "<" => rotate(-1.),
        "." | ">" => rotate(1.),
        _ => return false,
    }
    true
}

/// Set an absolute rotation (Z·Y·X Euler degrees) keeping the pivot (or the layer centre) fixed.
pub(in crate::app) fn set_euler(session: Session, layer: &LayerChannelSummary, degrees_xyz: [f64; 3]) {
    let Some(tool) = use_context::<PoseTool>() else {
        return;
    };
    let pose = effective_placement(layer);
    let pivot = pivot_for(tool, layer);
    let local = pose.inverse_point(pivot);
    let q = euler_zyx_to_quaternion(degrees_xyz);
    let rotation = match RigidPlacement::new(q, [0.; 3]) {
        Ok(rotation) => rotation,
        Err(message) => return session.fail(message),
    };
    let r = rotation.rotate(local);
    match RigidPlacement::new(q, std::array::from_fn(|d| pivot[d] - r[d])) {
        Ok(next) => session.set_image_placement(layer.layer_id, next, true),
        Err(message) => session.fail(message),
    }
}

fn quaternion_product(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// `R = Rz(z) · Ry(y) · Rx(x)` (degrees) as a unit quaternion.
pub(in crate::app) fn euler_zyx_to_quaternion(degrees_xyz: [f64; 3]) -> [f64; 4] {
    let [x, y, z] = degrees_xyz.map(f64::to_radians);
    quaternion_product(
        axis_rotation(2, z),
        quaternion_product(axis_rotation(1, y), axis_rotation(0, x)),
    )
}

/// Inverse of [`euler_zyx_to_quaternion`] (degrees `[x, y, z]`).
pub(in crate::app) fn quaternion_to_euler_zyx(pose: RigidPlacement) -> [f64; 3] {
    let m = pose.rotation_matrix();
    let y = (-m[2][0]).clamp(-1.0, 1.0).asin();
    let (x, z) = if m[2][0].abs() < 1.0 - 1e-12 {
        (m[2][1].atan2(m[2][2]), m[1][0].atan2(m[0][0]))
    } else {
        // Gimbal lock: fold x into z.
        (0.0, (-m[0][1]).atan2(m[1][1]))
    };
    [x, y, z].map(f64::to_degrees)
}

/// Parse a copied position (ROZT "Copy position" JSON, `datasetPhysical`) into scene world.
/// Accepts `physicalXyz`, or `voxelXyz` (reference voxels) when no physical position is given.
pub(in crate::app) fn parse_point(session: Session, text: &str) -> Result<[f64; 3], String> {
    let value: serde_json::Value =
        serde_json::from_str(text.trim()).map_err(|error| format!("not a copied position: {error}"))?;
    let triple = |key: &str| -> Option<[f64; 3]> {
        let array = value.get(key)?.as_array()?;
        (array.len() == 3)
            .then(|| std::array::from_fn(|i| array[i].as_f64().unwrap_or(f64::NAN)))
            .filter(|v: &[f64; 3]| v.iter().all(|x| x.is_finite()))
    };
    if let Some(space) = value.get("coordinateSpace").and_then(|v| v.as_str()) {
        if space != "datasetPhysical" {
            return Err(format!("unsupported coordinate space {space}"));
        }
    }
    if let Some(physical) = triple("physicalXyz") {
        return Ok(physical);
    }
    if let Some(voxel) = triple("voxelXyz") {
        return voxel_to_world(session, voxel).ok_or_else(|| "no reference image".into());
    }
    Err("the position has neither physicalXyz nor voxelXyz".into())
}

/// Pose JSON for export: when `layer` belongs to an armed set of several layers, a JSON array
/// with every armed layer (same schema each, `pivotXyz` the set's pivot); else one object.
pub(in crate::app) fn export_pose_json(session: Session, layer: &LayerChannelSummary) -> String {
    let tool = use_context::<PoseTool>();
    let group = tool
        .filter(|tool| tool.members_untracked().len() > 1 && untrack(|| tool.is_member(&layer.instance_id)))
        .map(|tool| tool.member_layers(session));
    match group {
        Some(layers) => {
            let pivot = tool.and_then(|tool| armed_pivot_world(session, tool));
            let values = layers
                .iter()
                .filter_map(|layer| {
                    let mut value: serde_json::Value = serde_json::from_str(&pose_json(session, layer)).ok()?;
                    value["pivotXyz"] = serde_json::json!(pivot);
                    Some(value)
                })
                .collect::<Vec<_>>();
            serde_json::to_string_pretty(&values).unwrap_or_default()
        }
        None => pose_json(session, layer),
    }
}

/// The armed or selected layer's pose as portable JSON (dataset physical units).
pub(in crate::app) fn pose_json(session: Session, layer: &LayerChannelSummary) -> String {
    let tool = use_context::<PoseTool>();
    let pose = effective_placement(layer);
    let m = pose.rotation_matrix();
    let t = pose.translation_xyz;
    let placement_matrix: Vec<[f64; 4]> = (0..3)
        .map(|r| [m[r][0], m[r][1], m[r][2], t[r]])
        .chain(std::iter::once([0., 0., 0., 1.]))
        .collect();
    // Voxel (level 0, continuous, voxel centres at n + 0.5 in the pane convention; here the
    // OME-Zarr convention: index n at its centre) to dataset physical.
    let s = layer.transform.scale;
    let o = layer.source_transform.translation;
    let voxel_matrix: Vec<[f64; 4]> = (0..3)
        .map(|r| {
            [
                m[r][0] * s[0],
                m[r][1] * s[1],
                m[r][2] * s[2],
                m[r][0] * o[0] + m[r][1] * o[1] + m[r][2] * o[2] + t[r],
            ]
        })
        .chain(std::iter::once([0., 0., 0., 1.]))
        .collect();
    let units = session.resources.workspace().spatial_units.get_untracked();
    serde_json::to_string_pretty(&serde_json::json!({
        "formatVersion": 1,
        "kind": "layerPlacement",
        "coordinateSpace": "datasetPhysical",
        "units": units,
        "dataset": session.identity.dataset().get_untracked(),
        "layerId": layer.layer_id,
        "instanceId": layer.instance_id,
        "name": layer.name,
        "sourcePath": layer.source_path,
        "rotationXyzw": pose.rotation_xyzw,
        "translationXyz": pose.translation_xyz,
        "eulerZyxDegrees": {"x": quaternion_to_euler_zyx(pose)[0], "y": quaternion_to_euler_zyx(pose)[1], "z": quaternion_to_euler_zyx(pose)[2], "convention": "R = Rz(z) * Ry(y) * Rx(x)"},
        "placementMatrix": placement_matrix,
        "placementMatrixNote": "maps the layer's authored physical coordinates (OME-Zarr scale and translation applied) to dataset physical: world = R * p + t",
        "voxelToPhysicalMatrix": voxel_matrix,
        "voxelToPhysicalNote": "maps level-0 voxel indices (x, y, z) of this layer to dataset physical",
        "pivotXyz": tool.and_then(|tool| tool.pivot_of_untracked(&layer.instance_id)),
    }))
    .unwrap_or_default()
}

/// Offer `text` as a file download.
pub(in crate::app) fn download_text(name: &str, text: &str) -> Result<(), String> {
    use wasm_bindgen::JsCast;
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or("browser document is unavailable")?;
    let parts = js_sys::Array::of1(&JsValue::from_str(text));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("application/json");
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options)
        .map_err(|_| "could not create the pose file".to_owned())?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)
        .map_err(|_| "could not create a download link".to_owned())?;
    let anchor = document
        .create_element("a")
        .map_err(|_| "could not create a download link".to_owned())?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "could not create a download link".to_owned())?;
    anchor.set_href(&url);
    anchor.set_download(name);
    anchor.click();
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(())
}

/// The first armed layer and the gizmo point (the armed set's pivot or default centre) in
/// world, for the 3D axis gizmo.
pub(in crate::app) fn volume_gizmo_state(session: Session, tool: PoseTool) -> Option<(LayerChannelSummary, [f64; 3])> {
    let instance = tool.target.get()?;
    let layer = session.resources.workspace().layers.with(|layers| {
        layers
            .iter()
            .find(|layer| layer.instance_id == instance && layer.layer_id != 0)
            .cloned()
    })?;
    let point = tool.armed_pivot().or_else(|| tool.default_pivot(session))?;
    Some((layer, point))
}

/// Start poses of the armed layers (for a 3D axis drag).
pub(in crate::app) fn armed_start_poses(session: Session, tool: PoseTool) -> Vec<(u64, RigidPlacement)> {
    member_poses(tool, session)
}

/// One 3D axis drag of the armed set: translate by `delta` (world) from `starts`. `commit`
/// records the drag as one undo step; otherwise the poses are only sent so the server frame
/// follows (no undo entry).
pub(in crate::app) fn volume_translate(
    session: Session,
    starts: &[(u64, RigidPlacement)],
    delta: [f64; 3],
    commit: bool,
) {
    let Ok(delta) = translated(RigidPlacement::IDENTITY, delta) else {
        return;
    };
    let poses = starts
        .iter()
        .filter_map(|&(id, start)| start.then(delta).ok().map(|next| (id, start, next)))
        .collect::<Vec<_>>();
    if commit {
        commit_poses(session, &poses);
    } else {
        apply_local_many(session, &poses.iter().map(|&(id, _, next)| (id, next)).collect::<Vec<_>>());
        for &(id, _, next) in &poses {
            session.set_image_placement_since(id, next, None);
        }
    }
}

/// Arm `instance` from a pane's context menu at `point` (dataset physical, on that pane's slice
/// `plane` at `cut`). The layer keeps its own pivot when that lies on this slice; otherwise the
/// pivot becomes the clicked point, so the gizmo is under the pointer in the pane the user used.
pub(in crate::app) fn arm_at(session: Session, tool: PoseTool, instance: String, plane: Plane, point: Option<[f64; 3]>) {
    tool.arm(session, Some(instance.clone()));
    if tool.target.get_untracked().as_deref() != Some(instance.as_str()) {
        return;
    }
    let Some(point) = point else { return };
    let c = plane.axes().2;
    let slice = |world: [f64; 3]| world_to_voxel(session, world).map(|voxel| voxel[c].floor());
    let keep = tool
        .pivot_of_untracked(&instance)
        .is_some_and(|pivot| slice(pivot).is_some() && slice(pivot) == slice(point));
    if !keep {
        tool.set_pivot_of(&instance, Some(point));
    }
}
