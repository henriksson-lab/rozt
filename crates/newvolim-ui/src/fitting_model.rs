//! Pure geometry and styling of fittings: member resolution, link endpoints through the layers' current
//! placements (and B-spline fields), link styling and filtering, 2D pane scenes clipped to the slab, the 3D camera
//! fit, arrangement composition and the built-in grid layout. No reactive state; unit-tested natively.

use newvolim_fitting::{Arrangement, Fitting, LinkFrame, LinkSet};
use newvolim_protocol::{
    FittingViewState, LayerChannelSummary, LayerTransformValue, LinkEncoding, OrthogonalPlane as Plane,
    RigidPlacement,
};
use std::collections::HashSet;
use std::sync::Arc;

/// Colour of the selected link.
pub(crate) const SELECTED_RGBA: [u8; 4] = [255, 213, 74, 255];

/// Stable 64-bit hash of a string (FNV-1a), for derived colours.
pub(crate) fn string_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// Index of the loaded layer each member resolves to: its `instanceId` when that instance is loaded, else the
/// first not yet used layer showing its `datasetId`.
pub(crate) fn resolve_members(fitting: &Fitting, layers: &[LayerChannelSummary]) -> Vec<Option<usize>> {
    let mut used = HashSet::new();
    let mut out: Vec<Option<usize>> = fitting
        .members
        .iter()
        .map(|m| {
            let index = m.instance_id.as_deref().and_then(|id| layers.iter().position(|l| l.instance_id == id));
            if let Some(index) = index {
                used.insert(index);
            }
            index
        })
        .collect();
    for (slot, member) in out.iter_mut().zip(&fitting.members) {
        if slot.is_none() {
            *slot = layers.iter().enumerate().position(|(i, l)| !used.contains(&i) && l.dataset_id == member.dataset_id);
            if let Some(index) = *slot {
                used.insert(index);
            }
        }
    }
    out
}

/// Where a point given in a layer's own frame is displayed in the shared physical (world) frame: through the
/// layer's B-spline field (if any; the displayed position of that tissue) and its current placement.
pub(crate) fn endpoint_world(layer: &LayerChannelSummary, frame: LinkFrame, point: [f64; 3]) -> [f64; 3] {
    let source = layer.source_transform;
    let mut physical = match frame {
        LinkFrame::Physical => point,
        LinkFrame::Voxel => std::array::from_fn(|d| source.translation[d] + point[d] * source.scale[d]),
    };
    if let Some(field) = layer.deformation.as_ref().map(|d| &d.field) {
        if let Ok(axes) = field.field_axes() {
            let along: [f64; 3] = std::array::from_fn(|d| axes.get(d).map_or(0.0, |&axis| physical[axis]));
            let shown = crate::plane_warp::displayed_position3(field, along);
            for (d, &axis) in axes.iter().enumerate() {
                physical[axis] = shown[d];
            }
        }
    }
    // Corner-based local coordinates: voxel centre `i` sits at `translation + (i + 1/2) * scale`.
    let local = std::array::from_fn(|d| physical[d] + 0.5 * source.scale[d]);
    layer.canonical_placement().transform_point(local)
}

/// World endpoints of one link (`None` when a member is not loaded).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LinkWorld {
    pub a: [f64; 3],
    pub b: [f64; 3],
    pub length: f64,
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0..3).map(|d| (a[d] - b[d]).powi(2)).sum::<f64>().sqrt()
}

/// World endpoints of every link of every set, aligned with `fitting.link_sets[s].links` (`None` when a member
/// is not loaded or its layer is hidden).
pub(crate) fn link_worlds(fitting: &Fitting, layers: &[LayerChannelSummary]) -> Vec<Vec<Option<LinkWorld>>> {
    let members = resolve_members(fitting, layers);
    let index = |member: &str| {
        fitting
            .members
            .iter()
            .position(|m| m.id == member)
            .and_then(|i| members[i])
            .map(|layer| &layers[layer])
            .filter(|layer| layer.visible)
    };
    fitting
        .link_sets
        .iter()
        .map(|set| {
            set.links
                .iter()
                .map(|link| {
                    let a = endpoint_world(index(&link.a.member)?, set.frame, link.a.point);
                    let b = endpoint_world(index(&link.b.member)?, set.frame, link.b.point);
                    Some(LinkWorld { a, b, length: distance(a, b) })
                })
                .collect()
        })
        .collect()
}

/// A link to draw, with its resolved style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DrawnLink {
    /// Index of the attached fitting, link set and link.
    pub fitting: usize,
    pub set: usize,
    pub link: usize,
    pub a: [f64; 3],
    pub b: [f64; 3],
    pub rgba: [u8; 4],
    pub width: f32,
    pub dashed: bool,
    pub selected: bool,
}

/// Identity of a link across views.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct LinkRef {
    pub fitting: String,
    pub set: String,
    pub link: String,
}

/// Whether a set is shown in this view.
pub(crate) fn set_visible(view: &FittingViewState, set: &LinkSet) -> bool {
    if view.link_sets.is_empty() {
        return true;
    }
    view.link_sets.iter().any(|s| s.id == set.id && s.visible)
}

/// Whether a category of a set is shown in this view.
pub(crate) fn category_visible(view: &FittingViewState, set: &LinkSet, category: &str) -> bool {
    let state = view.link_sets.iter().find(|s| s.id == set.id);
    if state.is_some_and(|s| s.hidden_categories.iter().any(|c| c == category)) {
        return false;
    }
    if state.is_some_and(|s| s.shown_categories.iter().any(|c| c == category)) {
        return true;
    }
    !set.categories.iter().any(|c| c.id == category && c.hidden)
}

/// Colour of a category: the document's colour or one derived from its name.
pub(crate) fn category_rgb(set: &LinkSet, category: &str) -> [u8; 3] {
    set.categories
        .iter()
        .find(|c| c.id == category)
        .and_then(|c| c.color)
        .unwrap_or_else(|| crate::overlay_colors::hashed_color(string_hash(category)))
}

/// Sequential ramp (dark blue, teal, yellow) for `t` in 0..=1.
pub(crate) fn ramp_rgb(t: f64) -> [u8; 3] {
    const STOPS: [[f64; 3]; 5] =
        [[68.0, 1.0, 84.0], [59.0, 82.0, 139.0], [33.0, 145.0, 140.0], [94.0, 201.0, 98.0], [253.0, 231.0, 37.0]];
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 } * (STOPS.len() - 1) as f64;
    let i = (t.floor() as usize).min(STOPS.len() - 2);
    let f = t - i as f64;
    std::array::from_fn(|c| (STOPS[i][c] + (STOPS[i + 1][c] - STOPS[i][c]) * f).round() as u8)
}

fn unit(value: f64, range: [f64; 2]) -> f64 {
    if range[1] > range[0] {
        ((value - range[0]) / (range[1] - range[0])).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Score range of a set: its declared range or the range of its scores.
pub(crate) fn score_range(set: &LinkSet) -> Option<[f64; 2]> {
    set.score_range.or_else(|| {
        let mut scores = set.links.iter().filter_map(|l| l.score);
        let first = scores.next()?;
        Some(scores.fold([first, first], |r, s| [r[0].min(s), r[1].max(s)]))
    })
}

/// The links to draw in the panes and the 3D view: `listed` without the fittings whose overlays are off
/// (`shown[f]` false). The same list when every fitting is shown; an empty one when none is, so the
/// overlays are not built at all.
pub(crate) fn overlay_links(listed: &Arc<Vec<DrawnLink>>, shown: &[bool]) -> Arc<Vec<DrawnLink>> {
    let on = |f: usize| shown.get(f).copied().unwrap_or(true);
    if listed.iter().all(|d| on(d.fitting)) {
        return listed.clone();
    }
    Arc::new(listed.iter().filter(|d| on(d.fitting)).copied().collect())
}

/// Links passing the view's filters, styled. `worlds[f]` are the link worlds of `attached[f]`.
pub(crate) fn drawn_links(
    attached: &[(FittingViewState, Arc<Fitting>)],
    worlds: &[Vec<Vec<Option<LinkWorld>>>],
    selected: Option<&LinkRef>,
) -> Vec<DrawnLink> {
    let mut out = Vec::new();
    for (f, (view, fitting)) in attached.iter().enumerate() {
        let Some(worlds) = worlds.get(f) else { continue };
        let style = &view.style;
        // Length ramp over the visible links of this fitting.
        let mut max_length = 0.0_f64;
        for (s, set) in fitting.link_sets.iter().enumerate() {
            if set_visible(view, set) {
                for world in worlds.get(s).into_iter().flatten().flatten() {
                    max_length = max_length.max(world.length);
                }
            }
        }
        for (s, set) in fitting.link_sets.iter().enumerate() {
            if !set_visible(view, set) {
                continue;
            }
            let range = score_range(set).unwrap_or([0.0, 1.0]);
            let set_rgb = crate::overlay_colors::hashed_color(string_hash(&set.id));
            for (l, link) in set.links.iter().enumerate() {
                let Some(Some(world)) = worlds.get(s).and_then(|w| w.get(l)) else { continue };
                if !category_visible(view, set, &link.category) {
                    continue;
                }
                if let (Some(min), Some(score)) = (style.min_score, link.score) {
                    if score < min {
                        continue;
                    }
                }
                let category = set.categories.iter().find(|c| c.id == link.category);
                let rgb = match style.color_by {
                    LinkEncoding::Category => category_rgb(set, &link.category),
                    LinkEncoding::Score => link.score.map_or([150, 150, 150], |s| ramp_rgb(unit(s, range))),
                    LinkEncoding::Length => ramp_rgb(1.0 - unit(world.length, [0.0, max_length])),
                    LinkEncoding::Set => set_rgb,
                    LinkEncoding::None => [255, 120, 40],
                };
                let factor = match style.width_by {
                    LinkEncoding::Score => link.score.map_or(0.5, |s| 0.5 + 1.5 * unit(s, range)),
                    LinkEncoding::Length => 0.5 + 1.5 * unit(world.length, [0.0, max_length]),
                    _ => 1.0,
                } as f32;
                let is_selected = selected.is_some_and(|r| r.fitting == fitting.id && r.set == set.id && r.link == link.id);
                out.push(DrawnLink {
                    fitting: f,
                    set: s,
                    link: l,
                    a: world.a,
                    b: world.b,
                    rgba: if is_selected { SELECTED_RGBA } else { [rgb[0], rgb[1], rgb[2], 230] },
                    width: style.width * factor + if is_selected { 2.0 } else { 0.0 },
                    dashed: category.is_some_and(|c| c.dashed),
                    selected: is_selected,
                });
            }
        }
    }
    // The selected link is drawn last (on top).
    out.sort_by_key(|d| d.selected);
    out
}

/// A segment to draw, in pane voxel or screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SceneSegment {
    pub from: [f64; 2],
    pub to: [f64; 2],
    pub width: f32,
    pub rgba: [u8; 4],
    pub dashed: bool,
}

/// A marker: a link end inside the shown slab (dot) or where a link leaves it (`exit`, diamond).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SceneMarker {
    pub at: [f64; 2],
    pub radius: f32,
    pub rgba: [u8; 4],
    pub exit: bool,
}

/// Primitives of one pane, with the segments for picking.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct LinkScene {
    pub segments: Vec<SceneSegment>,
    pub markers: Vec<SceneMarker>,
    pub hits: Vec<SegmentHit>,
}

/// A drawn segment in pane or screen coordinates, for picking.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SegmentHit {
    /// Index into the drawn links.
    pub drawn: usize,
    pub from: [f64; 2],
    pub to: [f64; 2],
}

/// Distance from `p` to the segment `a`-`b`.
pub(crate) fn segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len2 = d[0] * d[0] + d[1] * d[1];
    let t = if len2 > 0.0 { (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1])
}

/// The nearest segment within `radius` of `p` (the topmost when tied).
pub(crate) fn pick(hits: &[SegmentHit], p: [f64; 2], radius: f64) -> Option<usize> {
    hits.iter()
        .rev()
        .map(|h| (segment_distance(p, h.from, h.to), h.drawn))
        .filter(|(d, _)| *d <= radius)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, drawn)| drawn)
}

/// Links of one orthogonal pane in pane (reference voxel) coordinates. The displayed slab is
/// `[cut - before, cut + 1 + after)` along the pane normal. A link inside the slab is drawn whole with dots at its
/// ends; a link crossing it is clipped to the slab, with a diamond where it leaves; links missing it are skipped.
pub(crate) fn plane_scene(
    drawn: &[DrawnLink],
    reference: LayerTransformValue,
    plane: Plane,
    cut: u32,
    slab: (u32, u32),
) -> LinkScene {
    let (h, v, c) = plane.axes();
    let lo = f64::from(cut) - f64::from(slab.0);
    let hi = f64::from(cut) + 1.0 + f64::from(slab.1);
    let mut scene = LinkScene::default();
    for (index, link) in drawn.iter().enumerate() {
        let a = reference.world_to_voxel(link.a);
        let b = reference.world_to_voxel(link.b);
        let (ca, cb) = (a[c], b[c]);
        let (t0, t1) = if (cb - ca).abs() < 1e-12 {
            if ca >= lo && ca < hi { (0.0, 1.0) } else { continue }
        } else {
            let (ta, tb) = ((lo - ca) / (cb - ca), (hi - ca) / (cb - ca));
            let (enter, leave) = (ta.min(tb).max(0.0), ta.max(tb).min(1.0));
            if enter > leave {
                continue;
            }
            (enter, leave)
        };
        let at = |t: f64| [a[h] + (b[h] - a[h]) * t, a[v] + (b[v] - a[v]) * t];
        let (from, to) = (at(t0), at(t1));
        scene.segments.push(SceneSegment { from, to, width: link.width, rgba: link.rgba, dashed: link.dashed });
        scene.hits.push(SegmentHit { drawn: index, from, to });
        let radius = (link.width * 1.2).max(2.5);
        for (t, inside) in [(t0, t0 <= 0.0), (t1, t1 >= 1.0)] {
            scene.markers.push(SceneMarker {
                at: at(t),
                radius: if inside { radius } else { radius * 1.3 },
                rgba: link.rgba,
                exit: !inside,
            });
        }
    }
    scene
}

/// Placement of each member under `arrangement`, expressed so the view's fixed reference layer keeps its current
/// placement: `P_i = R * A_ref^-1 * A_i`, where `A_ref` is the arrangement's placement of the member shown by the
/// reference layer (identity when it has none) and `R` that layer's current placement. Members the arrangement
/// does not place are absent.
pub(crate) fn arrangement_poses(
    arrangement: &Arrangement,
    reference_member: Option<&str>,
    reference_current: RigidPlacement,
) -> Vec<(String, RigidPlacement, Option<bool>)> {
    let to_rigid = |p: newvolim_fitting::Placement| RigidPlacement::new(p.rotation_xyzw, p.translation_xyz).ok();
    let anchor = reference_member
        .and_then(|m| arrangement.placements.iter().find(|p| p.member == m))
        .and_then(|p| to_rigid(p.placement))
        .unwrap_or(RigidPlacement::IDENTITY);
    let Ok(anchor_inverse) = anchor.inverse() else { return Vec::new() };
    arrangement
        .placements
        .iter()
        .filter_map(|p| {
            let pose = to_rigid(p.placement)?.then(anchor_inverse).ok()?.then(reference_current).ok()?;
            Some((p.member.clone(), pose, p.visible))
        })
        .collect()
}

/// Inverse of [`arrangement_poses`]: the arrangement placement of a layer currently at `current`, in the frame of
/// an arrangement that places the reference member at `anchor`.
pub(crate) fn arrangement_placement(
    current: RigidPlacement,
    reference_current: RigidPlacement,
    anchor: RigidPlacement,
) -> Option<newvolim_fitting::Placement> {
    let pose = current.then(reference_current.inverse().ok()?).ok()?.then(anchor).ok()?;
    Some(newvolim_fitting::Placement { rotation_xyzw: pose.rotation_xyzw, translation_xyz: pose.translation_xyz })
}

/// Kinds offered as direct buttons, in this order.
pub(crate) const MAIN_ARRANGEMENT_KINDS: [&str; 3] = ["overview", "best", "partial"];

/// The arrangements shown as direct buttons: one per main kind (producer-written), in kind order.
pub(crate) fn main_arrangements(fitting: &Fitting) -> Vec<&Arrangement> {
    MAIN_ARRANGEMENT_KINDS
        .iter()
        .filter_map(|kind| fitting.arrangements.iter().find(|a| a.kind == *kind && a.author == newvolim_fitting::Author::Producer))
        .collect()
}

/// One entry of the arrangement picker.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ArrangementEntry {
    pub id: String,
    /// What the user reads (never the raw id when a label exists).
    pub label: String,
    /// Short extra text, e.g. a score.
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ArrangementGroup {
    pub title: String,
    pub entries: Vec<ArrangementEntry>,
}

fn arrangement_label(a: &Arrangement) -> String {
    if a.label.trim().is_empty() { a.id.clone() } else { a.label.clone() }
}

/// A question's display title: the search's title when known, else its id without a `Q-` prefix.
fn question_title(question: &str, titles: &std::collections::HashMap<String, String>) -> String {
    titles.get(question).cloned().unwrap_or_else(|| question.strip_prefix("Q-").unwrap_or(question).to_owned())
}

/// The arrangements that are not main buttons, grouped for the picker: one group per question (its alternatives,
/// with the question's own part stripped from their labels, highest score first), then "Saved and evaluated"
/// (user arrangements and evaluated ones, newest first), then everything else. `filter` keeps entries whose
/// label or group title contains it (case-insensitive); empty groups are dropped.
pub(crate) fn arrangement_groups(
    fitting: &Fitting,
    question_titles: &std::collections::HashMap<String, String>,
    filter: &str,
) -> Vec<ArrangementGroup> {
    let main: HashSet<&str> = main_arrangements(fitting).iter().map(|a| a.id.as_str()).collect();
    let by_id = |id: &str| fitting.arrangements.iter().find(|a| a.id == id);
    let score = |a: &Arrangement| a.score.filter(|s| s.is_finite());
    let mut used: HashSet<String> = HashSet::new();
    let mut groups = Vec::new();
    // Questions in the order the fitting lists them, then questions only named by arrangement metadata.
    let mut questions: Vec<(String, Vec<(Option<String>, String)>)> = fitting
        .questions
        .iter()
        .map(|q| {
            let mut members: Vec<(Option<String>, String)> =
                q.alternatives.iter().map(|alt| (Some(alt.alternative.clone()), alt.arrangement.clone())).collect();
            if let Some(whole) = &q.arrangement {
                members.insert(0, (None, whole.clone()));
            }
            (q.question.clone(), members)
        })
        .collect();
    for a in &fitting.arrangements {
        if let Some(q) = a.metadata.get("question").and_then(|q| q.as_str()) {
            match questions.iter_mut().find(|(id, _)| id == q) {
                Some((_, members)) if !members.iter().any(|(_, id)| *id == a.id) => members.push((None, a.id.clone())),
                Some(_) => {}
                None => questions.push((q.to_owned(), vec![(None, a.id.clone())])),
            }
        }
    }
    for (question, members) in questions {
        let title = question_title(&question, question_titles);
        let short = question.strip_prefix("Q-").unwrap_or(&question).to_owned();
        let mut entries: Vec<(Option<f64>, ArrangementEntry)> = members
            .iter()
            .filter_map(|(_, id)| by_id(id))
            .filter(|a| !main.contains(a.id.as_str()) || a.kind == "best")
            .map(|a| {
                let mut label = arrangement_label(a);
                // "junction:12|13: pose X (P 0.05)" under the question "junction:12|13" reads as "pose X (P 0.05)".
                if let Some(rest) = label.strip_prefix(&format!("{short}: ")) {
                    label = rest.to_owned();
                }
                (score(a), ArrangementEntry { id: a.id.clone(), label, detail: None })
            })
            .collect();
        entries.sort_by(|a, b| b.0.unwrap_or(f64::NEG_INFINITY).total_cmp(&a.0.unwrap_or(f64::NEG_INFINITY)));
        let mut seen = HashSet::new();
        let entries: Vec<ArrangementEntry> = entries.into_iter().map(|(_, e)| e).filter(|e| seen.insert(e.id.clone())).collect();
        for e in &entries {
            used.insert(e.id.clone());
        }
        if !entries.is_empty() {
            groups.push(ArrangementGroup { title, entries });
        }
    }
    let evaluated = |a: &Arrangement| a.author == newvolim_fitting::Author::User || a.kind.contains("eval") || a.id.starts_with("eval.");
    let mut saved: Vec<&Arrangement> =
        fitting.arrangements.iter().filter(|a| !used.contains(&a.id) && !main.contains(a.id.as_str()) && evaluated(a)).collect();
    saved.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    let saved_entries: Vec<ArrangementEntry> = saved
        .iter()
        .map(|a| ArrangementEntry {
            id: a.id.clone(),
            label: arrangement_label(a),
            detail: (a.author == newvolim_fitting::Author::User).then(|| "saved".to_owned()),
        })
        .collect();
    for e in &saved_entries {
        used.insert(e.id.clone());
    }
    if !saved_entries.is_empty() {
        groups.push(ArrangementGroup { title: "Saved and evaluated".into(), entries: saved_entries });
    }
    let other: Vec<ArrangementEntry> = fitting
        .arrangements
        .iter()
        .filter(|a| !used.contains(&a.id) && !main.contains(a.id.as_str()))
        .map(|a| ArrangementEntry { id: a.id.clone(), label: arrangement_label(a), detail: None })
        .collect();
    if !other.is_empty() {
        groups.push(ArrangementGroup { title: "Other".into(), entries: other });
    }
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return groups;
    }
    groups
        .into_iter()
        .filter_map(|mut g| {
            let title_hit = g.title.to_lowercase().contains(&needle);
            if !title_hit {
                g.entries.retain(|e| e.label.to_lowercase().contains(&needle));
            }
            (!g.entries.is_empty()).then_some(g)
        })
        .collect()
}

/// Natural sort key: digit runs compare by value ("2" < "10").
pub(crate) fn natural_key(text: &str) -> Vec<(u8, u64, String)> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut n = 0u64;
            while let Some(&d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                n = n.saturating_mul(10).saturating_add(u64::from(d as u8 - b'0'));
                chars.next();
            }
            out.push((0, n, String::new()));
        } else {
            let mut s = String::new();
            while let Some(&d) = chars.peek().filter(|d| !d.is_ascii_digit()) {
                s.extend(d.to_lowercase());
                chars.next();
            }
            out.push((1, 0, s));
        }
    }
    out
}

/// Default group key of a layer name: the name without its trailing letters ("10b" -> "10", "disk 7a" -> "disk 7").
pub(crate) fn name_group(name: &str) -> String {
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_alphabetic()).trim_end_matches(['-', '_', ' ', '.']);
    if trimmed.is_empty() { name.to_owned() } else { trimmed.to_owned() }
}

/// One layer to lay out.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayoutItem {
    pub name: String,
    /// Group key (a row of the grid), `None` in alphabetical mode.
    pub group: Option<String>,
    pub order: Option<f64>,
    /// Bounding box centre and size in the layer's local frame (before its placement).
    pub centre_local: [f64; 3],
    pub size_local: [f64; 3],
    pub current: RigidPlacement,
    /// The fixed reference layer: the whole grid is shifted so it stays.
    pub reference: bool,
}

/// Local bounding box (centre, size) of a layer, from its level-0 shape and calibration.
pub(crate) fn layer_box(layer: &LayerChannelSummary) -> Option<([f64; 3], [f64; 3])> {
    let storage = layer.storage.as_ref()?;
    let t = layer.source_transform;
    let shape = [storage.level0_shape_zyx[2], storage.level0_shape_zyx[1], storage.level0_shape_zyx[0]];
    let size: [f64; 3] = std::array::from_fn(|d| shape[d] as f64 * t.scale[d]);
    Some((std::array::from_fn(|d| t.translation[d] + 0.5 * size[d]), size))
}

/// Grid placements keeping each layer's rotation: one row per group (rows in natural order of the key, members by
/// `order` then name), or a near-square grid in natural name order when no item has a group. Cells are as large as
/// the largest rotated box plus a 15 % gap; rows run along +y, columns along +x.
pub(crate) fn grid_layout(items: &[LayoutItem]) -> Vec<RigidPlacement> {
    if items.is_empty() {
        return Vec::new();
    }
    let rotated_size = |item: &LayoutItem| -> [f64; 3] {
        let m = item.current.rotation_matrix();
        std::array::from_fn(|r| (0..3).map(|c| m[r][c].abs() * item.size_local[c]).sum())
    };
    let mut cell = [0.0_f64; 3];
    for item in items {
        let size = rotated_size(item);
        for d in 0..3 {
            cell[d] = cell[d].max(size[d] * 1.15);
        }
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    let item_key = |i: &usize| {
        let item = &items[*i];
        (
            item.group.as_deref().map(natural_key),
            item.order.map(|o| (o * 1e6) as i64),
            natural_key(&item.name),
        )
    };
    order.sort_by_key(item_key);
    let grouped = items.iter().any(|i| i.group.is_some());
    let columns = (items.len() as f64).sqrt().ceil().max(1.0) as usize;
    let mut cells = vec![(0usize, 0usize); items.len()];
    let (mut row, mut column, mut previous) = (0usize, 0usize, None::<Option<String>>);
    for (n, &i) in order.iter().enumerate() {
        if grouped {
            let key = items[i].group.clone();
            if let Some(previous) = &previous {
                if *previous != key {
                    row += 1;
                    column = 0;
                }
            }
            previous = Some(key);
            cells[i] = (row, column);
            column += 1;
        } else {
            cells[i] = (n / columns, n % columns);
        }
    }
    let mut poses: Vec<RigidPlacement> = items
        .iter()
        .zip(&cells)
        .map(|(item, &(row, column))| {
            let target = [column as f64 * cell[0], row as f64 * cell[1], 0.0];
            let centre = item.current.rotate(item.centre_local);
            RigidPlacement::new(item.current.rotation_xyzw, std::array::from_fn(|d| target[d] - centre[d]))
                .unwrap_or(item.current)
        })
        .collect();
    if let Some(r) = items.iter().position(|i| i.reference) {
        let now = items[r].current.transform_point(items[r].centre_local);
        let planned = poses[r].transform_point(items[r].centre_local);
        let shift: [f64; 3] = std::array::from_fn(|d| now[d] - planned[d]);
        for pose in &mut poses {
            pose.translation_xyz = std::array::from_fn(|d| pose.translation_xyz[d] + shift[d]);
        }
        poses[r] = items[r].current;
    }
    poses
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{LayerTransformValue, PinnedDatasetVersion};
    use serde_json::json;

    fn layer(instance: &str, dataset: &str, placement: RigidPlacement) -> LayerChannelSummary {
        let transform = LayerTransformValue { scale: [2.0, 2.0, 4.0], translation: [10.0, 0.0, 0.0], placement };
        serde_json::from_value::<LayerChannelSummary>(json!({
            "layerId": 0, "instanceId": instance, "datasetId": dataset,
            "publication": serde_json::to_value(PinnedDatasetVersion::new(std::num::NonZeroU64::new(1).unwrap())).unwrap(),
            "sourceRevision": "r", "sourcePath": "/x", "name": instance, "visible": true,
            "transform": serde_json::to_value(transform).unwrap(),
            "sourceTransform": serde_json::to_value(LayerTransformValue { placement: RigidPlacement::IDENTITY, ..transform }).unwrap(),
            "channels": []
        }))
        .unwrap()
    }

    fn fitting() -> Fitting {
        serde_json::from_value(json!({
            "id": "f", "members": [
                {"id": "a", "datasetId": "A", "instanceId": "primary"},
                {"id": "b", "datasetId": "B"},
                {"id": "c", "datasetId": "C"}],
            "arrangements": [{"id": "best", "placements": [
                {"member": "a", "placement": {"translationXyz": [100, 0, 0]}},
                {"member": "b", "placement": {"translationXyz": [100, 50, 0]}}]}],
            "linkSets": [{"id": "s", "categories": [{"id": "cand", "dashed": true, "color": [1, 2, 3]}], "links": [
                {"id": "E1", "a": {"member": "a", "point": [12, 0, 0]}, "b": {"member": "b", "point": [12, 0, 0]}, "score": 0.9, "category": "conf"},
                {"id": "E2", "a": {"member": "a", "point": [0, 0, 0]}, "b": {"member": "b", "point": [0, 0, 8]}, "score": 0.1, "category": "cand"},
                {"id": "E3", "a": {"member": "a", "point": [0, 0, 0]}, "b": {"member": "c", "point": [0, 0, 0]}}]}]
        }))
        .unwrap()
    }

    #[test]
    fn members_resolve_by_instance_then_dataset() {
        let layers = vec![layer("primary", "A", RigidPlacement::IDENTITY), layer("peer-1", "B", RigidPlacement::IDENTITY)];
        assert_eq!(resolve_members(&fitting(), &layers), vec![Some(0), Some(1), None]);
    }

    #[test]
    fn endpoints_follow_placement_and_voxel_frame() {
        let moved = RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [5.0, 0.0, 0.0]).unwrap();
        let l = layer("peer", "B", moved);
        // Physical (12, 0, 0) is voxel centre 1 along x: local corner coordinate 12 + 1 = 13, then +5.
        assert_eq!(endpoint_world(&l, LinkFrame::Physical, [12.0, 0.0, 0.0]), [18.0, 1.0, 2.0]);
        assert_eq!(endpoint_world(&l, LinkFrame::Voxel, [1.0, 0.0, 0.0]), [18.0, 1.0, 2.0]);
        let layers = vec![layer("primary", "A", RigidPlacement::IDENTITY), l];
        let worlds = link_worlds(&fitting(), &layers);
        assert!((worlds[0][0].unwrap().length - 5.0).abs() < 1e-12, "the live residual is the placement offset");
        assert!(worlds[0][2].is_none(), "member c is not loaded");
        let mut hidden = layers.clone();
        hidden[1].visible = false;
        assert!(link_worlds(&fitting(), &hidden)[0][0].is_none(), "links to hidden layers are not drawn");
    }

    #[test]
    fn styling_filters_and_selection() {
        let layers = vec![layer("primary", "A", RigidPlacement::IDENTITY), layer("peer", "B", RigidPlacement::IDENTITY)];
        let fitting = Arc::new(fitting());
        let worlds = vec![link_worlds(&fitting, &layers)];
        let mut view = FittingViewState::new("f");
        let attached = vec![(view.clone(), fitting.clone())];
        let all = drawn_links(&attached, &worlds, None);
        assert_eq!(all.len(), 2);
        assert!(all[1].dashed);
        assert_eq!(&all[1].rgba[..3], &[1, 2, 3]);
        view.style.min_score = Some(0.5);
        let selected = LinkRef { fitting: "f".into(), set: "s".into(), link: "E1".into() };
        let filtered = drawn_links(&[(view.clone(), fitting.clone())], &worlds, Some(&selected));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].rgba, SELECTED_RGBA);
        view.style.min_score = None;
        view.link_sets = vec![newvolim_protocol::LinkSetViewState {
            id: "s".into(), visible: true, hidden_categories: vec!["cand".into()], shown_categories: vec![] }];
        assert_eq!(drawn_links(&[(view, fitting)], &worlds, None).len(), 1);
    }

    #[test]
    fn hidden_overlays_draw_nothing_and_keep_the_list() {
        let layers = vec![layer("primary", "A", RigidPlacement::IDENTITY), layer("peer", "B", RigidPlacement::IDENTITY)];
        let fitting = Arc::new(fitting());
        let worlds = vec![link_worlds(&fitting, &layers)];
        let mut view = FittingViewState::new("f");
        view.link_sets = vec![newvolim_protocol::LinkSetViewState {
            id: "s".into(), visible: true, hidden_categories: vec!["cand".into()], shown_categories: vec![] }];
        let listed = Arc::new(drawn_links(&[(view.clone(), fitting.clone())], &worlds, None));
        assert_eq!(listed.len(), 1);
        assert!(Arc::ptr_eq(&overlay_links(&listed, &[true]), &listed), "all shown: the same list, no copy");
        assert!(overlay_links(&listed, &[false]).is_empty(), "overlays off: nothing to build");
        // Turning the overlays off and on again does not touch the per-set and per-category settings.
        let mut toggled = view.clone();
        toggled.show_overlays = false;
        toggled.show_overlays = true;
        assert_eq!(toggled, view);
        assert_eq!(*Arc::new(drawn_links(&[(toggled, fitting)], &worlds, None)), *listed);
    }

    #[test]
    fn plane_scene_clips_to_slab() {
        let reference = LayerTransformValue { scale: [1.0; 3], translation: [0.0; 3], placement: RigidPlacement::IDENTITY };
        let link = |a: [f64; 3], b: [f64; 3]| DrawnLink {
            fitting: 0, set: 0, link: 0, a, b, rgba: [1, 2, 3, 255], width: 2.0, dashed: false, selected: false };
        let drawn = vec![
            link([0.0, 0.0, 5.5], [10.0, 0.0, 5.5]),  // in the slice
            link([0.0, 0.0, 0.0], [0.0, 10.0, 10.0]), // crosses it
            link([0.0, 0.0, 7.5], [10.0, 0.0, 9.0]),  // misses it
        ];
        let scene = plane_scene(&drawn, reference, Plane::Xy, 5, (0, 0));
        let hits = &scene.hits;
        assert_eq!(scene.segments.len(), 2);
        assert_eq!(scene.segments[0].from, [0.0, 0.0]);
        assert_eq!(scene.segments[0].to, [10.0, 0.0]);
        // The crossing link is clipped to z in [5, 6): y in [5, 6), both ends leave the slab (diamonds).
        assert_eq!(scene.segments[1].from, [0.0, 5.0]);
        assert_eq!(scene.segments[1].to, [0.0, 6.0]);
        assert!(scene.markers[2..].iter().all(|m| m.exit));
        assert!(scene.markers[..2].iter().all(|m| !m.exit));
        assert_eq!(pick(hits, [0.2, 5.5], 1.0), Some(1));
        assert_eq!(pick(hits, [5.0, 0.5], 1.0), Some(0));
        assert_eq!(pick(hits, [50.0, 50.0], 1.0), None);
        // A thick slab takes the third link too.
        assert_eq!(plane_scene(&drawn, reference, Plane::Xy, 5, (0, 3)).segments.len(), 3);
    }

    #[test]
    fn arrangements_keep_the_reference_fixed_and_round_trip() {
        let f = fitting();
        let reference_now = RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [1.0, 2.0, 3.0]).unwrap();
        let poses = arrangement_poses(&f.arrangements[0], Some("a"), reference_now);
        let pose = |m: &str| poses.iter().find(|p| p.0 == m).unwrap().1;
        assert_eq!(pose("a").translation_xyz, reference_now.translation_xyz);
        // b sits 50 along y from a, as in the arrangement.
        assert!((pose("b").translation_xyz[1] - 52.0).abs() < 1e-12);
        let anchor = RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [100.0, 0.0, 0.0]).unwrap();
        let back = arrangement_placement(pose("b"), reference_now, anchor).unwrap();
        assert!((back.translation_xyz[0] - 100.0).abs() < 1e-9 && (back.translation_xyz[1] - 50.0).abs() < 1e-9);
    }

    #[test]
    fn grid_layout_groups_rows_and_keeps_the_reference() {
        let item = |name: &str, group: Option<&str>, reference: bool| LayoutItem {
            name: name.into(),
            group: group.map(str::to_owned),
            order: None,
            centre_local: [5.0, 5.0, 5.0],
            size_local: [10.0, 10.0, 10.0],
            current: RigidPlacement::IDENTITY,
            reference,
        };
        let items = vec![item("10a", Some("10"), true), item("2b", Some("2"), false), item("2a", Some("2"), false), item("10b", Some("10"), false)];
        let poses = grid_layout(&items);
        let centre = |i: usize| poses[i].transform_point(items[i].centre_local);
        assert_eq!(poses[0], RigidPlacement::IDENTITY, "the reference stays");
        // Rows: group 2 first (2a, 2b), then group 10 (10a, 10b); 11.5 cells.
        assert!((centre(2)[1] - centre(1)[1]).abs() < 1e-9 && centre(1)[0] > centre(2)[0]);
        assert!((centre(0)[1] - centre(2)[1] - 11.5).abs() < 1e-9);
        assert!((centre(3)[0] - centre(0)[0] - 11.5).abs() < 1e-9);
        assert_eq!(name_group("10b"), "10");
        assert_eq!(name_group("disk 7a"), "disk 7");
        assert!(natural_key("2") < natural_key("10"));
    }

    #[test]
    fn arrangement_picker_groups_questions_saved_and_other() {
        let f: Fitting = serde_json::from_value(json!({
            "id": "f", "members": [{"id": "a", "datasetId": "A"}],
            "arrangements": [
                {"id": "overview", "label": "Overview", "kind": "overview"},
                {"id": "best", "label": "Best assembly", "kind": "best", "score": 0.5},
                {"id": "partial", "label": "As far as known", "kind": "partial"},
                {"id": "q.j1.A", "label": "junction:1|2: pose A (P 0.10)", "kind": "alternative", "score": 0.1,
                 "metadata": {"question": "Q-junction:1|2"}},
                {"id": "q.j1.B", "label": "junction:1|2: pose B (P 0.60)", "kind": "alternative", "score": 0.6,
                 "metadata": {"question": "Q-junction:1|2"}},
                {"id": "q.siblings:disk13.alt2", "label": "siblings:disk13: swap", "kind": "alternative",
                 "metadata": {"question": "Q-siblings:disk13"}},
                {"id": "eval.user-1", "label": "Evaluated hand pose", "kind": "evaluated", "createdAtMs": 5},
                {"id": "user-2", "label": "My pose", "author": "user", "createdAtMs": 9},
                {"id": "misc", "label": "Something else", "kind": "alternative"}
            ],
            "questions": [{"question": "Q-junction:1|2", "alternatives": [
                {"alternative": "none", "arrangement": "best"}, {"alternative": "A", "arrangement": "q.j1.A"},
                {"alternative": "B", "arrangement": "q.j1.B"}]}]
        }))
        .unwrap();
        assert_eq!(main_arrangements(&f).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["overview", "best", "partial"]);
        let titles = std::collections::HashMap::from([("Q-junction:1|2".to_owned(), "Which pose joins 1 and 2?".to_owned())]);
        let groups = arrangement_groups(&f, &titles, "");
        let names: Vec<&str> = groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(names, ["Which pose joins 1 and 2?", "siblings:disk13", "Saved and evaluated", "Other"]);
        // Alternatives by score, the question's part stripped; best stays listed as an alternative.
        let labels: Vec<&str> = groups[0].entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["pose B (P 0.60)", "Best assembly", "pose A (P 0.10)"]);
        assert_eq!(groups[1].entries[0].id, "q.siblings:disk13.alt2");
        assert_eq!(groups[1].entries[0].label, "swap");
        // Newest first.
        assert_eq!(groups[2].entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["user-2", "eval.user-1"]);
        assert_eq!(groups[3].entries[0].id, "misc");
        // Search by label or by question title.
        let hits = arrangement_groups(&f, &titles, "swap");
        assert_eq!(hits.len(), 1);
        assert_eq!(arrangement_groups(&f, &titles, "joins 1")[0].entries.len(), 3);
    }
}
