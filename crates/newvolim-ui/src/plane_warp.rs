//! Native-testable geometry for B-spline displaced image layers. No IO, stores or DOM.
//!
//! A pane point `p` (reference level-0 voxel coordinates, corner based, on the pane's cut) maps
//! to the displaced layer's level voxel by
//!
//! ```text
//! world = reference.voxel_to_world(p)
//! phys  = placement^-1(world) - scale0 / 2        (layer NGFF physical frame, micrometres)
//! q     = phys + D(phys)                           (pull-back displacement)
//! voxel = world_to_source(placement(q + scale0 / 2))
//! ```
//!
//! Everything except `D` is affine, so the renderer receives the two affine maps as exact
//! coefficients and evaluates only the cubic B-spline sum per fragment.

use newvolim_protocol::{
    bspline_weights, BSplineDisplacementV1, LayerTransformValue,
};

use crate::plane_mapping::Affine3;

/// Exact affine coefficients of one pane's mapping into one displaced layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WarpMapping {
    pub phys_origin: [f64; 3],
    pub phys_h: [f64; 3],
    pub phys_v: [f64; 3],
    /// Row-major linear part of `voxel = linear * phys + offset`.
    pub vox_linear: [[f64; 3]; 3],
    pub vox_offset: [f64; 3],
}

impl WarpMapping {
    /// `reference` and `layer` are level-0 layer transforms (the layer's includes its rigid
    /// placement); `voxel_to_world` is the layer's admitted pyramid-level matrix.
    pub(crate) fn new(
        reference: LayerTransformValue,
        layer: LayerTransformValue,
        voxel_to_world: [[f64; 4]; 3],
        axes: (usize, usize, usize),
        cut: f64,
    ) -> Option<Self> {
        let (h, v, c) = axes;
        let half = layer.scale.map(|value| value * 0.5);
        let world_to_source = Affine3(voxel_to_world).inverse()?;
        let phys = |a: f64, b: f64| {
            let mut point = [0.0; 3];
            point[h] = a;
            point[v] = b;
            point[c] = cut;
            let local = layer
                .placement
                .inverse_point(reference.voxel_to_world(point));
            std::array::from_fn::<f64, 3, _>(|d| local[d] - half[d])
        };
        let voxel = |q: [f64; 3]| {
            world_to_source.transform_point(
                layer
                    .placement
                    .transform_point(std::array::from_fn(|d| q[d] + half[d])),
            )
        };
        let phys_origin = phys(0.0, 0.0);
        let at_h = phys(1.0, 0.0);
        let at_v = phys(0.0, 1.0);
        let vox_offset = voxel([0.0; 3]);
        let columns: [[f64; 3]; 3] = std::array::from_fn(|axis| {
            let mut unit = [0.0; 3];
            unit[axis] = 1.0;
            let value = voxel(unit);
            std::array::from_fn(|row| value[row] - vox_offset[row])
        });
        let mapping = Self {
            phys_origin,
            phys_h: std::array::from_fn(|d| at_h[d] - phys_origin[d]),
            phys_v: std::array::from_fn(|d| at_v[d] - phys_origin[d]),
            vox_linear: std::array::from_fn(|row| std::array::from_fn(|col| columns[col][row])),
            vox_offset,
        };
        let finite = mapping
            .phys_origin
            .iter()
            .chain(&mapping.phys_h)
            .chain(&mapping.phys_v)
            .chain(mapping.vox_linear.iter().flatten())
            .chain(&mapping.vox_offset)
            .all(|value| value.is_finite());
        finite.then_some(mapping)
    }

    pub(crate) fn physical(&self, pane: [f64; 2]) -> [f64; 3] {
        std::array::from_fn(|d| {
            self.phys_origin[d] + self.phys_h[d] * pane[0] + self.phys_v[d] * pane[1]
        })
    }

    pub(crate) fn voxel(&self, physical: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|row| {
            self.vox_offset[row]
                + (0..3)
                    .map(|col| self.vox_linear[row][col] * physical[col])
                    .sum::<f64>()
        })
    }

    /// Continuous corner-based level voxel sampled for pane point `pane`.
    pub(crate) fn sample_voxel(
        &self,
        pane: [f64; 2],
        field: Option<&BSplineDisplacementV1>,
    ) -> [f64; 3] {
        let mut physical = self.physical(pane);
        if let Some(field) = field {
            if let Ok(axes) = field.field_axes() {
                let at: [f64; 3] = std::array::from_fn(|d| axes.get(d).map_or(0.0, |axis| physical[*axis]));
                let d = field.displacement3(at);
                for (component, axis) in axes.iter().enumerate() {
                    physical[*axis] += d[component];
                }
            }
        }
        self.voxel(physical)
    }

    /// Unit normal of the pane plane expressed in level voxel axes.
    fn voxel_plane_normal(&self) -> [f64; 3] {
        let du = std::array::from_fn::<f64, 3, _>(|row| {
            (0..3)
                .map(|col| self.vox_linear[row][col] * self.phys_h[col])
                .sum()
        });
        let dv = std::array::from_fn::<f64, 3, _>(|row| {
            (0..3)
                .map(|col| self.vox_linear[row][col] * self.phys_v[col])
                .sum()
        });
        let n = [
            du[1] * dv[2] - du[2] * dv[1],
            du[2] * dv[0] - du[0] * dv[2],
            du[0] * dv[1] - du[1] * dv[0],
        ];
        let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-300);
        n.map(|value| value / length)
    }

    /// Level voxels per pane unit along the two pane axes.
    fn voxel_rates(&self) -> [f64; 2] {
        let rate = |direction: [f64; 3]| {
            (0..3)
                .map(|row| {
                    (0..3)
                        .map(|col| self.vox_linear[row][col] * direction[col])
                        .sum::<f64>()
                        .powi(2)
                })
                .sum::<f64>()
                .sqrt()
        };
        [rate(self.phys_h), rate(self.phys_v)]
    }
}

/// A displacement bound used instead of a concrete field when planning: every box is grown by
/// `micrometres[k]` along displaced physical axis `axes[k]` (two or three components). Planning
/// against a quantised bound keeps the planned resources valid while knots move within that
/// bound, so an edit is only a control-grid upload. Each component has its own bound, so a field
/// that displaces little along the slice normal neither thickens boxes nor widens slice culling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WarpMargin {
    pub axes: [Option<usize>; 3],
    pub micrometres: [f64; 3],
}

impl WarpMargin {
    /// `(physical axis, bound)` for every displaced component.
    fn components(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.axes
            .iter()
            .zip(self.micrometres)
            .filter_map(|(axis, bound)| axis.map(|axis| (axis, bound)))
    }

    /// Growth of a level-voxel box along voxel axis `d`.
    fn voxel_extra(&self, mapping: &WarpMapping, d: usize) -> f64 {
        self.components()
            .map(|(axis, bound)| bound * mapping.vox_linear[d][axis].abs())
            .sum()
    }

    /// Euclidean length of the bound vector.
    fn length(&self) -> f64 {
        self.components().map(|(_, bound)| bound * bound).sum::<f64>().sqrt()
    }
}

/// Quantised planning bound for a field: per component, the largest control magnitude (summed
/// over grid levels) rounded up to a whole quantum plus one spare quantum (the B-spline is a
/// convex combination of controls).
pub(crate) fn planning_margin(field: &BSplineDisplacementV1) -> Option<WarpMargin> {
    const QUANTUM_UM: f64 = 64.0;
    let axes = field.field_axes().ok()?;
    let maxima = field.max_abs_control3();
    Some(WarpMargin {
        axes: std::array::from_fn(|d| axes.get(d).copied()),
        micrometres: std::array::from_fn(|k| {
            (maxima[k] / QUANTUM_UM).ceil() * QUANTUM_UM + QUANTUM_UM
        }),
    })
}

/// [`planning_margin`] memoised per field identity. The bound scans every control of every level,
/// and display keys and warp planning asked for it per displaced layer on every camera or cut
/// change. `identity` must change whenever the field does: callers pass the instance, dataset
/// and deformation revision (local edits get fresh browser-local revisions).
pub(crate) fn planning_margin_for(
    identity: (&str, &str, u64),
    field: &BSplineDisplacementV1,
) -> Option<WarpMargin> {
    type Key = (String, String, u64);
    thread_local! {
        static MARGINS: std::cell::RefCell<std::collections::HashMap<Key, Option<WarpMargin>>> =
            Default::default();
    }
    let (instance, dataset, revision) = identity;
    let key = (instance.to_owned(), dataset.to_owned(), revision);
    if let Some(margin) = MARGINS.with(|margins| margins.borrow().get(&key).copied()) {
        return margin;
    }
    let margin = planning_margin(field);
    MARGINS.with(|margins| {
        let mut margins = margins.borrow_mut();
        if margins.len() >= 1024 {
            margins.clear();
        }
        margins.insert(key, margin);
    });
    margin
}

/// One source sub-box required by a pane, with a conservative pane-space footprint.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WarpBoxPlan {
    pub chunk_xyz: [u32; 3],
    /// `[x0, y0, z0, x1, y1, z1)` level voxel indices inside the chunk.
    pub voxel_box: [u32; 6],
    /// `[h0, v0, h1, v1]` pane coordinates outside which no fragment can sample this box.
    pub pane_bounds: [f64; 4],
}

const THIN_AXIS_NORMAL: f64 = 0.9;
const THIN_QUANTUM: u32 = 8;

/// Sample the visible pane region on a lattice, map each sample through the displacement and
/// collect every storage chunk that any pane pixel can read. Neighbouring lattice samples bound
/// the mapped footprint between them, so the result is conservative for any smooth field.
/// [`plan_warp_boxes_uncached`] with a small cache keyed by the exact inputs. Repeated passes
/// over the same view (progressive fetching, restyles, knot edits within the planning margin)
/// replan nothing; with many displaced instances planning dominated each pass.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_warp_boxes(
    mapping: &WarpMapping,
    field: Option<&BSplineDisplacementV1>,
    margin: Option<WarpMargin>,
    bounds: [f64; 4],
    dimensions: [u32; 3],
    chunk_shape: [u32; 3],
    max_boxes: usize,
) -> Result<Vec<WarpBoxPlan>, String> {
    thread_local! {
        static PLANS: std::cell::RefCell<std::collections::HashMap<String, Vec<WarpBoxPlan>>> =
            Default::default();
    }
    if plane_misses_layer(mapping, margin, dimensions) {
        return Ok(Vec::new());
    }
    if field.is_some() {
        return plan_warp_boxes_uncached(mapping, field, margin, bounds, dimensions, chunk_shape, max_boxes);
    }
    let key = format!("{mapping:?}|{margin:?}|{bounds:?}|{dimensions:?}|{chunk_shape:?}|{max_boxes}");
    if let Some(plan) = PLANS.with(|plans| plans.borrow().get(&key).cloned()) {
        return Ok(plan);
    }
    let plan = plan_warp_boxes_uncached(mapping, field, margin, bounds, dimensions, chunk_shape, max_boxes)?;
    PLANS.with(|plans| {
        let mut plans = plans.borrow_mut();
        if plans.len() >= 512 {
            plans.clear();
        }
        plans.insert(key, plan.clone());
    });
    Ok(plan)
}

/// Whether the pane's (infinite) plane misses the layer's level-voxel extent grown by the
/// displacement bound, so no pane point can sample this layer and planning can be skipped. The
/// margin reaches along every displaced axis, which includes the deformation's reach along the
/// pane normal (a slice just outside the stack can still show displaced tissue).
pub(crate) fn plane_misses_layer(
    mapping: &WarpMapping,
    margin: Option<WarpMargin>,
    dimensions: [u32; 3],
) -> bool {
    let normal = mapping.voxel_plane_normal();
    let origin = mapping.sample_voxel([0.0, 0.0], None);
    let extra: [f64; 3] = std::array::from_fn(|d| {
        2.0 + margin.map_or(0.0, |margin| margin.voxel_extra(mapping, d))
    });
    let (mut below, mut above) = (false, false);
    for corner in 0..8 {
        let distance = (0..3)
            .map(|d| {
                let value = if corner >> d & 1 == 0 {
                    -extra[d]
                } else {
                    f64::from(dimensions[d]) + extra[d]
                };
                (value - origin[d]) * normal[d]
            })
            .sum::<f64>();
        below |= distance <= 0.0;
        above |= distance >= 0.0;
    }
    !(below && above)
}

fn plan_warp_boxes_uncached(
    mapping: &WarpMapping,
    field: Option<&BSplineDisplacementV1>,
    margin: Option<WarpMargin>,
    bounds: [f64; 4],
    dimensions: [u32; 3],
    chunk_shape: [u32; 3],
    max_boxes: usize,
) -> Result<Vec<WarpBoxPlan>, String> {
    if chunk_shape.contains(&0) || dimensions.contains(&0) {
        return Err("invalid storage chunk geometry".into());
    }
    if !(bounds[2] > bounds[0] && bounds[3] > bounds[1]) {
        return Ok(Vec::new());
    }
    let rates = mapping.voxel_rates();
    let target = f64::from(*chunk_shape.iter().min().unwrap_or(&1)).max(1.0) / 4.0;
    let span = [bounds[2] - bounds[0], bounds[3] - bounds[1]];
    let mut steps = [0usize; 2];
    for axis in 0..2 {
        let step = (target / rates[axis].max(1e-12)).max(span[axis] / 256.0);
        steps[axis] = ((span[axis] / step).ceil() as usize).clamp(1, 256);
    }
    let step = [
        span[0] / steps[0] as f64,
        span[1] / steps[1] as f64,
    ];
    let columns = steps[0] + 1;
    let rows = steps[1] + 1;
    let mut voxels = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        for column in 0..columns {
            let pane = [
                bounds[0] + column as f64 * step[0],
                bounds[1] + row as f64 * step[1],
            ];
            voxels.push(mapping.sample_voxel(pane, field));
        }
    }
    let normal = mapping.voxel_plane_normal();
    let extra: [f64; 3] = margin.map_or([0.0; 3], |margin| {
        std::array::from_fn(|d| margin.voxel_extra(mapping, d))
    });
    let counts: [u32; 3] =
        std::array::from_fn(|d| dimensions[d].div_ceil(chunk_shape[d]));
    // A box's pane footprint is where its voxels can be *sampled from*; with a displacement of
    // up to `margin` the sampling pane point may be that far from the undisplaced one.
    let pane_margin: [f64; 2] = margin.map_or([0.0; 2], |margin| {
        let length = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
        [
            margin.length() / length(mapping.phys_h),
            margin.length() / length(mapping.phys_v),
        ]
    });
    let mut boxes = std::collections::BTreeMap::<[u32; 3], ([i64; 6], [f64; 4])>::new();
    for row in 0..rows {
        for column in 0..columns {
            let index = row * columns + column;
            let centre = voxels[index];
            let mut radius: [f64; 3] = std::array::from_fn(|d| 1.0 + extra[d]);
            for (dr, dc) in [(0_isize, 1_isize), (0, -1), (1, 0), (-1, 0)] {
                let r = row as isize + dr;
                let c = column as isize + dc;
                if r < 0 || c < 0 || r >= rows as isize || c >= columns as isize {
                    continue;
                }
                let other = voxels[r as usize * columns + c as usize];
                for d in 0..3 {
                    radius[d] = radius[d].max((other[d] - centre[d]).abs() * 0.5 + 1.0 + extra[d]);
                }
            }
            let lo: [i64; 3] = std::array::from_fn(|d| {
                ((centre[d] - radius[d]).floor() as i64).max(0)
            });
            let hi: [i64; 3] = std::array::from_fn(|d| {
                ((centre[d] + radius[d]).ceil() as i64).min(i64::from(dimensions[d]))
            });
            if (0..3).any(|d| hi[d] <= lo[d]) {
                continue;
            }
            let pane = [
                bounds[0] + column as f64 * step[0],
                bounds[1] + row as f64 * step[1],
            ];
            let footprint = [
                pane[0] - step[0] - pane_margin[0],
                pane[1] - step[1] - pane_margin[1],
                pane[0] + step[0] + pane_margin[0],
                pane[1] + step[1] + pane_margin[1],
            ];
            let first: [u32; 3] =
                std::array::from_fn(|d| (lo[d] as u32) / chunk_shape[d]);
            let last: [u32; 3] = std::array::from_fn(|d| {
                ((hi[d] - 1).max(0) as u32 / chunk_shape[d]).min(counts[d] - 1)
            });
            for z in first[2]..=last[2] {
                for y in first[1]..=last[1] {
                    for x in first[0]..=last[0] {
                        let chunk = [x, y, z];
                        let entry = boxes.entry(chunk).or_insert((
                            [i64::MAX, i64::MAX, i64::MAX, i64::MIN, i64::MIN, i64::MIN],
                            [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
                        ));
                        for d in 0..3 {
                            let c0 = i64::from(chunk[d] * chunk_shape[d]);
                            let c1 = (c0 + i64::from(chunk_shape[d])).min(i64::from(dimensions[d]));
                            entry.0[d] = entry.0[d].min(lo[d].max(c0));
                            entry.0[d + 3] = entry.0[d + 3].max(hi[d].min(c1));
                        }
                        entry.1[0] = entry.1[0].min(footprint[0]);
                        entry.1[1] = entry.1[1].min(footprint[1]);
                        entry.1[2] = entry.1[2].max(footprint[2]);
                        entry.1[3] = entry.1[3].max(footprint[3]);
                    }
                }
            }
            if boxes.len() > max_boxes {
                return Err(format!(
                    "warped view needs more than {max_boxes} source boxes; zoom in or use a coarser level"
                ));
            }
        }
    }
    Ok(boxes
        .into_iter()
        .filter_map(|(chunk, (range, pane_bounds))| {
            let mut voxel_box = [0_u32; 6];
            for d in 0..3 {
                let c0 = chunk[d] * chunk_shape[d];
                let c1 = (c0 + chunk_shape[d]).min(dimensions[d]);
                let (lo, hi) = (range[d].max(i64::from(c0)) as u32, range[d + 3].min(i64::from(c1)) as u32);
                if hi <= lo {
                    return None;
                }
                // Only an axis nearly normal to the pane is cropped. In-plane axes keep the whole
                // chunk so panning reuses resident textures; thin ranges are quantised so small
                // cut or knot changes usually keep the same identity.
                let (lo, hi) = if normal[d].abs() >= THIN_AXIS_NORMAL {
                    if hi - lo <= 2 {
                        (lo, hi)
                    } else {
                        (
                            (c0 + (lo - c0) / THIN_QUANTUM * THIN_QUANTUM).max(c0),
                            (c0 + (hi - c0).div_ceil(THIN_QUANTUM) * THIN_QUANTUM).min(c1),
                        )
                    }
                } else {
                    (c0, c1)
                };
                voxel_box[d] = lo;
                voxel_box[d + 3] = hi;
            }
            Some(WarpBoxPlan {
                chunk_xyz: chunk,
                voxel_box,
                pane_bounds,
            })
        })
        .collect())
}

/// Copy `voxel_box` out of one storage chunk's x-fastest words.
pub(crate) fn crop_chunk_words<T: Copy>(
    words: &[T],
    chunk_origin: [u32; 3],
    chunk_extent: [u32; 3],
    voxel_box: [u32; 6],
) -> Option<Vec<T>> {
    let size: [usize; 3] = std::array::from_fn(|d| (voxel_box[d + 3] - voxel_box[d]) as usize);
    let extent = chunk_extent.map(|value| value as usize);
    if words.len() != extent[0] * extent[1] * extent[2] {
        return None;
    }
    let local: [usize; 3] = std::array::from_fn(|d| (voxel_box[d] - chunk_origin[d]) as usize);
    if (0..3).any(|d| local[d] + size[d] > extent[d]) {
        return None;
    }
    let mut out = Vec::with_capacity(size[0] * size[1] * size[2]);
    for z in 0..size[2] {
        for y in 0..size[1] {
            let start = local[0] + extent[0] * ((local[1] + y) + extent[1] * (local[2] + z));
            out.extend_from_slice(&words[start..start + size[0]]);
        }
    }
    Some(out)
}

/// Displayed position of the tissue at physical point `p`: the solution `x` of `x + D(x) = p`
/// (fixed-point iteration; the field is a small, smooth perturbation).
pub(crate) fn displayed_position(field: &BSplineDisplacementV1, p: [f64; 2]) -> [f64; 2] {
    let mut x = p;
    for _ in 0..8 {
        let d = field.displacement(x);
        x = [p[0] - d[0], p[1] - d[1]];
    }
    x
}

/// Where the tissue of field point `p` (along the field axes) is displayed: the solution `x` of
/// `x + D(x) = p` (fixed-point iteration; converges since the fold limit keeps |J| < 1).
pub(crate) fn displayed_position3(field: &BSplineDisplacementV1, p: [f64; 3]) -> [f64; 3] {
    let mut x = p;
    // A contraction with rate |J| <= 0.75 under the fold limit (typically a few percent): stop
    // once an update moves the point by less than 0.1 um (at most 12 iterations).
    for _ in 0..12 {
        let d = field.displacement3(x);
        let next: [f64; 3] = std::array::from_fn(|c| p[c] - d[c]);
        let step = (0..3).map(|c| (next[c] - x[c]).abs()).fold(0.0_f64, f64::max);
        x = next;
        if step < 0.1 {
            break;
        }
    }
    x
}

/// A rigid motion of knot positions along the field axes (two or three): rotate by `angle`
/// (radians, from field axis `plane.0` towards `plane.1`) about `pivot`, then translate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct KnotMotion3 {
    pub translate: [f64; 3],
    pub angle: f64,
    /// Field-axis indices spanning the rotation plane (the pane plane).
    pub plane: (usize, usize),
    pub pivot: [f64; 3],
}

impl KnotMotion3 {
    /// The motion applied by `fraction` of its translation and angle.
    pub(crate) fn apply(&self, p: [f64; 3], fraction: f64) -> [f64; 3] {
        let (sin, cos) = (self.angle * fraction).sin_cos();
        let (a, b) = self.plane;
        let mut out = p;
        let (da, db) = (p[a] - self.pivot[a], p[b] - self.pivot[b]);
        out[a] = self.pivot[a] + cos * da - sin * db;
        out[b] = self.pivot[b] + sin * da + cos * db;
        std::array::from_fn(|c| out[c] + fraction * self.translate[c])
    }
}

/// Proportional-editing weights: every knot within `radius_spacings` (in units of the smallest
/// in-plane knot spacing, physical distance) of a selected knot follows the motion with weight
/// `(1 - (d / r)^2)^2`; selected knots have weight 1. `radius_spacings <= 0` selects only.
pub(crate) fn proportional_weights(
    field: &BSplineDisplacementV1,
    selected: &[newvolim_protocol::KnotIndex],
    radius_spacings: f64,
) -> Vec<(newvolim_protocol::KnotIndex, f64)> {
    let mut out: Vec<(newvolim_protocol::KnotIndex, f64)> = selected.iter().map(|knot| (*knot, 1.0)).collect();
    if radius_spacings <= 0.0 || selected.is_empty() {
        return out;
    }
    let unit = field.spacing_um.iter().take(2).fold(f64::INFINITY, |a, b| a.min(*b));
    let radius = radius_spacings * unit;
    let chosen: std::collections::HashSet<newvolim_protocol::KnotIndex> = selected.iter().copied().collect();
    let positions: Vec<[f64; 3]> = selected.iter().map(|knot| field.knot_position3(*knot)).collect();
    for knot in field.knots() {
        if chosen.contains(&knot) {
            continue;
        }
        let p = field.knot_position3(knot);
        let distance = positions
            .iter()
            .map(|q| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt())
            .fold(f64::INFINITY, f64::min);
        if distance < radius {
            let u = distance / radius;
            out.push((knot, (1.0 - u * u).powi(2)));
        }
    }
    out
}

/// Multi-knot solve for fields with two or three axes: the coefficients of `knots` (only) are
/// solved so that each knot's tissue is displayed at its target, by conjugate gradients on the
/// normal equations of the sparse collocation system (16 or 64 taps per row).
pub(crate) fn solve_knots3(
    start: &BSplineDisplacementV1,
    knots: &[newvolim_protocol::KnotIndex],
    targets: &[[f64; 3]],
) -> BSplineDisplacementV1 {
    let mut field = start.clone();
    if knots.is_empty() || knots.len() != targets.len() {
        return field;
    }
    let dims = start.dims();
    let counts = start.counts();
    let column: std::collections::HashMap<newvolim_protocol::KnotIndex, usize> =
        knots.iter().enumerate().map(|(c, knot)| (*knot, c)).collect();
    let mut rows: Vec<Vec<(usize, f64)>> = Vec::with_capacity(targets.len());
    let mut rhs: [Vec<f64>; 3] = Default::default();
    for (knot, target) in knots.iter().zip(targets) {
        let taps: Vec<(i64, [f64; 4])> = (0..3)
            .map(|d| if d < dims { bspline_weights((target[d] - start.origin_um[d]) / start.spacing_um[d]) } else { (0, [1.0, 0.0, 0.0, 0.0]) })
            .collect();
        let mut row = Vec::with_capacity(64);
        let mut selected_part = [0.0; 3];
        for (e, wz) in taps[2].1.iter().enumerate().take(if dims == 3 { 4 } else { 1 }) {
            let k = taps[2].0 + e as i64;
            for (a, wy) in taps[1].1.iter().enumerate() {
                let i = taps[1].0 + a as i64;
                for (b, wx) in taps[0].1.iter().enumerate() {
                    let j = taps[0].0 + b as i64;
                    if !(0..counts[0] as i64).contains(&j) || !(0..counts[1] as i64).contains(&i) || !(0..counts[2] as i64).contains(&k) {
                        continue;
                    }
                    let index = [j as usize, i as usize, k as usize];
                    if let Some(&c) = column.get(&index) {
                        let w = wz * wy * wx;
                        row.push((c, w));
                        let value = start.control3(index);
                        for d in 0..3 {
                            selected_part[d] += w * value[d];
                        }
                    }
                }
            }
        }
        let position = start.knot_position3(*knot);
        let total = start.displacement3(*target);
        for d in 0..3 {
            rhs[d].push(position[d] - target[d] - (total[d] - selected_part[d]));
        }
        rows.push(row);
    }
    let n = knots.len();
    let ridge = 1e-9;
    for component in 0..dims {
        let x0: Vec<f64> = knots.iter().map(|knot| start.control3(*knot)[component]).collect();
        let apply = |x: &[f64]| -> Vec<f64> {
            let mut out: Vec<f64> = x.iter().map(|value| ridge * value).collect();
            for row in &rows {
                let ax: f64 = row.iter().map(|(c, w)| w * x[*c]).sum();
                for (c, w) in row {
                    out[*c] += w * ax;
                }
            }
            out
        };
        let mut b: Vec<f64> = x0.iter().map(|value| ridge * value).collect();
        for (row, value) in rows.iter().zip(&rhs[component]) {
            for (c, w) in row {
                b[*c] += w * value;
            }
        }
        let mut x = x0.clone();
        let ax = apply(&x);
        let mut r: Vec<f64> = b.iter().zip(&ax).map(|(b, a)| b - a).collect();
        let mut p = r.clone();
        let mut rr: f64 = r.iter().map(|v| v * v).sum();
        let scale: f64 = b.iter().map(|v| v * v).sum::<f64>().max(1e-30);
        for _ in 0..(4 * n).max(50) {
            if rr <= 1e-26 * scale {
                break;
            }
            let ap = apply(&p);
            let pap: f64 = p.iter().zip(&ap).map(|(p, a)| p * a).sum();
            if pap <= 0.0 {
                break;
            }
            let alpha = rr / pap;
            for k in 0..n {
                x[k] += alpha * p[k];
                r[k] -= alpha * ap[k];
            }
            let next: f64 = r.iter().map(|v| v * v).sum();
            let beta = next / rr;
            rr = next;
            for k in 0..n {
                p[k] = r[k] + beta * p[k];
            }
        }
        for (knot, value) in knots.iter().zip(x) {
            let mut current = field.control3(*knot);
            current[component] = value;
            field.set_control3(*knot, current);
        }
    }
    field
}

/// Whether every neighbour pair touching a moved knot is within the edited grid's fold limit, or
/// (for a loaded grid that exceeds it) no worse than in `start`.
fn moved_fold_ok(start: &BSplineDisplacementV1, field: &BSplineDisplacementV1, knots: &[newvolim_protocol::KnotIndex]) -> bool {
    let limit = field.base_fold_limit();
    knots.iter().all(|knot| {
        let at = knot.map(|v| v as i64);
        (0..field.dims()).all(|axis| {
            [-1_i64, 1].iter().all(|step| {
                let mut other = at;
                other[axis] += step;
                (0..field.dims()).all(|c| {
                    let now = field.coefficient_at(c, at) - field.coefficient_at(c, other);
                    let before = start.coefficient_at(c, at) - start.coefficient_at(c, other);
                    let bound = limit * field.spacing_um[axis];
                    now.abs() <= bound * (1.0 + 1e-9) || now.abs() <= before.abs() * (1.0 + 1e-9)
                })
            })
        })
    })
}

/// Move `knots` (with proportional weights) by `motion` as far as the fold limit allows: knot
/// `k`'s tissue goes from `displayed[k]` towards `motion(displayed[k])` by its weight. The whole
/// motion is scaled back by bisection, so the edit stops coherently at the limit. Returns the
/// field and the applied fraction.
pub(crate) fn move_knots_fold_safe3(
    start: &BSplineDisplacementV1,
    knots: &[(newvolim_protocol::KnotIndex, f64)],
    displayed: &[[f64; 3]],
    motion: KnotMotion3,
) -> (BSplineDisplacementV1, f64) {
    let indices: Vec<newvolim_protocol::KnotIndex> = knots.iter().map(|(knot, _)| *knot).collect();
    let tolerance = 1e-3 * start.spacing_um.iter().fold(f64::INFINITY, |a, b| a.min(*b));
    let attempt = |fraction: f64| {
        let targets: Vec<[f64; 3]> = knots
            .iter()
            .zip(displayed)
            .map(|((_, weight), point)| {
                let moved = motion.apply(*point, fraction);
                std::array::from_fn(|c| point[c] + weight * (moved[c] - point[c]))
            })
            .collect();
        let field = solve_knots3(start, &indices, &targets);
        let reached = indices.iter().zip(&targets).all(|(knot, target)| {
            let position = field.knot_position3(*knot);
            let d = field.displacement3(*target);
            (0..field.dims()).map(|c| (target[c] + d[c] - position[c]).powi(2)).sum::<f64>().sqrt() <= tolerance
        });
        let feasible = reached && moved_fold_ok(start, &field, &indices);
        (field, feasible)
    };
    let (full, feasible) = attempt(1.0);
    if feasible {
        return (full, 1.0);
    }
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for _ in 0..20 {
        let middle = 0.5 * (low + high);
        if attempt(middle).1 {
            low = middle;
        } else {
            high = middle;
        }
    }
    (attempt(low).0, low)
}

#[cfg(test)]
mod tests {
    #[test]
    fn three_axis_multi_knot_motion_with_falloff_stays_rigid_and_fold_safe() {
        let flat = BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [12000.0, 12000.0], [2000.0, 2000.0]);
        let field = flat.with_added_axis(2, 0.0, 4000.0, 2000.0).unwrap();
        let selected = vec![[3, 3, 2], [4, 3, 2], [3, 4, 2], [4, 4, 2]];
        // Without falloff: the selection moves rigidly in the XZ plane (field axes 0 and 2).
        let knots: Vec<_> = selected.iter().map(|k| (*k, 1.0)).collect();
        let displayed: Vec<[f64; 3]> = selected.iter().map(|k| displayed_position3(&field, field.knot_position3(*k))).collect();
        let pivot = [7000.0, 7000.0, 2000.0];
        let motion = KnotMotion3 { translate: [120.0, 0.0, -80.0], angle: 0.0, plane: (0, 2), pivot };
        let (moved, fraction) = move_knots_fold_safe3(&field, &knots, &displayed, motion);
        assert_eq!(fraction, 1.0);
        for (knot, point) in selected.iter().zip(&displayed) {
            let shown = displayed_position3(&moved, moved.knot_position3(*knot));
            let target = motion.apply(*point, 1.0);
            assert!((0..3).all(|c| (shown[c] - target[c]).abs() < 1e-3), "{shown:?} {target:?}");
        }
        // A long motion stops at the limit; with falloff it reaches further before stopping.
        let far = KnotMotion3 { translate: [3000.0, 0.0, 0.0], angle: 0.0, plane: (0, 1), pivot };
        let (alone, limited) = move_knots_fold_safe3(&field, &knots, &displayed, far);
        assert!(limited < 1.0 && !alone.exceeds_fold_limit());
        let weighted = proportional_weights(&field, &selected, 3.0);
        assert!(weighted.len() > selected.len());
        let shown: Vec<[f64; 3]> = weighted.iter().map(|(k, _)| displayed_position3(&field, field.knot_position3(*k))).collect();
        let (smooth, further) = move_knots_fold_safe3(&field, &weighted, &shown, far);
        assert!(further > 1.5 * limited, "{further} vs {limited}");
        assert!(!smooth.exceeds_fold_limit());
    }

    use super::*;
    use newvolim_protocol::RigidPlacement;

    fn test_field() -> BSplineDisplacementV1 {
        let mut field = BSplineDisplacementV1::zero_covering(
            [0, 1],
            [0.0, 0.0],
            [10_000.0, 8_000.0],
            [1_000.0, 1_000.0],
        );
        // A smooth existing displacement so the solve works against a nonzero background.
        for i in 0..field.ny() {
            for j in 0..field.nx() {
                field.set_control(i, j, [30.0 * (i as f64 * 0.7).sin(), -20.0 * (j as f64 * 0.5).cos()]);
            }
        }
        field
    }

    /// Knots `[j, i, 0]` of a two-axis block.
    fn block(i0: usize, j0: usize, rows: usize, columns: usize) -> Vec<newvolim_protocol::KnotIndex> {
        (i0..i0 + rows).flat_map(|i| (j0..j0 + columns).map(move |j| [j, i, 0])).collect()
    }

    fn displayed(field: &BSplineDisplacementV1, knots: &[newvolim_protocol::KnotIndex]) -> Vec<[f64; 3]> {
        knots.iter().map(|knot| displayed_position_precise(field, field.knot_position3(*knot))).collect()
    }

    fn displayed_position_precise(field: &BSplineDisplacementV1, p: [f64; 3]) -> [f64; 3] {
        let mut x = p;
        for _ in 0..60 {
            let d = field.displacement3(x);
            x = std::array::from_fn(|c| p[c] - d[c]);
        }
        x
    }

    fn unweighted(knots: &[newvolim_protocol::KnotIndex]) -> Vec<(newvolim_protocol::KnotIndex, f64)> {
        knots.iter().map(|knot| (*knot, 1.0)).collect()
    }

    #[test]
    fn two_axis_multi_knot_translate_and_rotate_land_every_selected_knot_on_its_target() {
        let start = test_field();
        let selected = block(3, 4, 3, 2);
        let before = displayed(&start, &selected);
        let pivot: [f64; 3] = std::array::from_fn(|c| before.iter().map(|p| p[c]).sum::<f64>() / 6.0);
        for motion in [
            KnotMotion3 { translate: [120.0, -80.0, 0.0], angle: 0.0, plane: (0, 1), pivot },
            KnotMotion3 { translate: [0.0; 3], angle: 3f64.to_radians(), plane: (0, 1), pivot },
        ] {
            let (field, fraction) = move_knots_fold_safe3(&start, &unweighted(&selected), &before, motion);
            assert_eq!(fraction, 1.0);
            let after = displayed(&field, &selected);
            for (point, moved) in before.iter().zip(&after) {
                let target = motion.apply(*point, 1.0);
                assert!((moved[0] - target[0]).hypot(moved[1] - target[1]) < 1e-3, "{moved:?} vs {target:?}");
            }
            // Unselected coefficients are unchanged.
            for knot in start.knots() {
                if !selected.contains(&knot) {
                    assert_eq!(field.control3(knot), start.control3(knot));
                }
            }
        }
    }

    #[test]
    fn single_knot_motion_lands_its_tissue_and_changes_only_that_knot() {
        let start = test_field();
        let knot = [[5, 4, 0]];
        let before = displayed(&start, &knot);
        let motion = KnotMotion3 { translate: [50.0, 20.0, 0.0], angle: 0.0, plane: (0, 1), pivot: before[0] };
        let (field, fraction) = move_knots_fold_safe3(&start, &unweighted(&knot), &before, motion);
        assert_eq!(fraction, 1.0);
        let shown = displayed_position_precise(&field, field.knot_position3(knot[0]));
        assert!((shown[0] - before[0][0] - 50.0).abs() < 1e-3 && (shown[1] - before[0][1] - 20.0).abs() < 1e-3);
        let changed: Vec<_> = start.knots().filter(|k| field.control3(*k) != start.control3(*k)).collect();
        assert_eq!(changed, knot.to_vec());
    }

    #[test]
    fn a_large_two_axis_motion_stops_at_the_fold_limit() {
        let start = test_field();
        let selected = block(2, 2, 2, 3);
        let before = displayed(&start, &selected);
        let motion = KnotMotion3 { translate: [600.0, 0.0, 0.0], angle: 0.0, plane: (0, 1), pivot: before[0] };
        let (field, fraction) = move_knots_fold_safe3(&start, &unweighted(&selected), &before, motion);
        assert!(fraction > 0.0 && fraction < 1.0, "{fraction}");
        assert!(!field.exceeds_fold_limit(), "{:?}", field.fold_violations().first());
        assert!(field.max_jacobian_entry() > 0.99 * newvolim_protocol::BSPLINE_MAX_JACOBIAN_ENTRY);
        // Far beyond the selected coefficients' reach the motion is limited too, never faked.
        let far = KnotMotion3 { translate: [5_000.0, 0.0, 0.0], ..motion };
        let (_, far_fraction) = move_knots_fold_safe3(&start, &unweighted(&selected), &before, far);
        assert!(far_fraction < 0.2, "{far_fraction}");
        // The selection still moved rigidly, by the achieved fraction.
        let after = displayed(&field, &selected);
        for (point, moved) in before.iter().zip(&after) {
            let target = motion.apply(*point, fraction);
            assert!((moved[0] - target[0]).hypot(moved[1] - target[1]) < 1e-3);
        }
    }

    #[test]
    fn single_knot_falloff_moves_further_than_the_knot_alone() {
        let start = BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [16_000.0, 16_000.0], [2_000.0, 2_000.0]);
        let knot = vec![[4, 4, 0]];
        let shown = displayed(&start, &knot);
        let motion = KnotMotion3 { translate: [3_000.0, 0.0, 0.0], angle: 0.0, plane: (0, 1), pivot: shown[0] };
        let (_, alone) = move_knots_fold_safe3(&start, &unweighted(&knot), &shown, motion);
        let weighted = proportional_weights(&start, &knot, 2.0);
        let shown = displayed(&start, &weighted.iter().map(|(k, _)| *k).collect::<Vec<_>>());
        let (field, with_falloff) = move_knots_fold_safe3(&start, &weighted, &shown, motion);
        assert!(with_falloff > 1.5 * alone, "{with_falloff} vs {alone}");
        assert!(!field.exceeds_fold_limit());
    }

    fn field() -> BSplineDisplacementV1 {
        let mut field = BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [4000.0, 4000.0], [1000.0, 1000.0]);
        field.ctrl_um.set(0, 0, 3, 3, 120.0);
        field.ctrl_um.set(1, 0, 2, 4, -80.0);
        field
    }

    fn transform(scale: [f64; 3], translation: [f64; 3]) -> LayerTransformValue {
        LayerTransformValue {
            scale,
            translation,
            placement: RigidPlacement::IDENTITY,
        }
    }

    #[test]
    fn per_component_bounds_cover_every_sampled_pixel() {
        let reference = transform([40.0; 3], [0.0; 3]);
        let layer = transform([40.0, 40.0, 100.0], [0.0; 3]);
        let matrix = [[40.0, 0.0, 0.0, 0.0], [0.0, 40.0, 0.0, 0.0], [0.0, 0.0, 100.0, 0.0]];
        let mut field = BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [4000.0, 4000.0], [1000.0, 1000.0]);
        field.ctrl_um.set(0, 0, 3, 3, 600.0);
        field.ctrl_um.set(0, 0, 2, 2, -450.0);
        field.ctrl_um.set(1, 0, 2, 4, 30.0);
        let margin = WarpMargin { axes: [Some(0), Some(1), None], micrometres: [704.0, 128.0, 0.0] };
        for (axes, cut) in [((0, 1, 2), 20.5), ((0, 2, 1), 51.5), ((1, 2, 0), 47.5), ((1, 0, 2), 10.5), ((2, 0, 1), 60.5)] {
            let mapping = WarpMapping::new(reference, layer, matrix, axes, cut).unwrap();
            let dims = [100, 110, 26];
            let chunks = [32, 32, 16];
            let bounds = [0.0, 0.0, 120.0, 120.0];
            let bounded = plan_warp_boxes(&mapping, None, Some(margin), bounds, dims, chunks, 4096).unwrap();
            for row in 0..240 {
                for column in 0..240 {
                    let pane = [column as f64 * 0.5 + 0.25, row as f64 * 0.5 + 0.25];
                    let voxel = mapping.sample_voxel(pane, Some(&field)).map(f64::floor);
                    if (0..3).any(|d| voxel[d] < 0.0 || voxel[d] >= f64::from(dims[d])) {
                        continue;
                    }
                    let covered = bounded.iter().any(|plan| {
                        (0..3).all(|d| {
                            voxel[d] >= f64::from(plan.voxel_box[d])
                                && voxel[d] < f64::from(plan.voxel_box[d + 3])
                        }) && pane[0] >= plan.pane_bounds[0]
                            && pane[0] <= plan.pane_bounds[2]
                            && pane[1] >= plan.pane_bounds[1]
                            && pane[1] <= plan.pane_bounds[3]
                    });
                    assert!(covered, "{axes:?} pane {pane:?} voxel {voxel:?}");
                }
            }
        }
    }

    #[test]
    fn slices_outside_the_displaced_reach_are_culled() {
        let reference = transform([40.0; 3], [0.0; 3]);
        let layer = transform([40.0; 3], [0.0; 3]);
        let matrix = [[40.0, 0.0, 0.0, 0.0], [0.0, 40.0, 0.0, 0.0], [0.0, 0.0, 40.0, 0.0]];
        let dims = [100, 110, 64];
        let in_plane = WarpMargin { axes: [Some(0), Some(1), None], micrometres: [200.0; 3] };
        let with_z = WarpMargin { axes: [Some(0), Some(1), Some(2)], micrometres: [200.0; 3] };
        // A large in-plane bound with a small normal bound still culls a slice past that reach.
        let flat = WarpMargin { axes: [Some(0), Some(1), Some(2)], micrometres: [2000.0, 2000.0, 40.0] };
        let misses = |cut: f64, margin: Option<WarpMargin>| {
            let mapping = WarpMapping::new(reference, layer, matrix, (0, 1, 2), cut).unwrap();
            plane_misses_layer(&mapping, margin, dims)
        };
        assert!(!misses(20.5, Some(in_plane)));
        assert!(!misses(63.5, None));
        // Three slices past the stack: only a field displacing z (5 voxels here) reaches it.
        assert!(misses(67.5, Some(in_plane)));
        assert!(!misses(67.5, Some(with_z)));
        assert!(misses(80.5, Some(with_z)));
        assert!(misses(-12.5, Some(with_z)));
        assert!(!misses(66.5, Some(flat)) && misses(68.5, Some(flat)));
        // Rotated panes: a YZ slice beyond x is culled, one inside is not.
        let yz = |cut: f64| {
            let mapping = WarpMapping::new(reference, layer, matrix, (1, 2, 0), cut).unwrap();
            plane_misses_layer(&mapping, Some(in_plane), dims)
        };
        assert!(!yz(50.5) && !yz(103.5) && yz(120.5));
        // A culled plane plans no boxes either way.
        let mapping = WarpMapping::new(reference, layer, matrix, (0, 1, 2), 67.5).unwrap();
        let exact = plan_warp_boxes_uncached(&mapping, None, Some(in_plane), [0.0, 0.0, 120.0, 120.0], dims, [32, 32, 16], 4096).unwrap();
        assert!(exact.is_empty());
    }

    #[test]
    fn identity_mapping_without_field_is_the_native_voxel() {
        let reference = transform([40.0; 3], [-100.0, 200.0, 0.0]);
        let layer = transform([40.0; 3], [-100.0, 200.0, 0.0]);
        let level1 = [[80.0, 0.0, 0.0, -100.0], [0.0, 80.0, 0.0, 200.0], [0.0, 0.0, 80.0, 0.0]];
        let mapping = WarpMapping::new(reference, layer, level1, (0, 1, 2), 3.5).unwrap();
        let voxel = mapping.sample_voxel([10.25, 6.75], None);
        assert!((voxel[0] - 5.125).abs() < 1e-9 && (voxel[1] - 3.375).abs() < 1e-9);
        assert!((voxel[2] - 1.75).abs() < 1e-9);
        // NGFF physical: voxel-centre convention.
        let phys = mapping.physical([0.5, 0.5]);
        assert!((phys[0] + 100.0).abs() < 1e-9 && (phys[1] - 200.0).abs() < 1e-9);
    }

    #[test]
    fn displacement_is_a_pull_back_in_layer_physical_micrometres() {
        let reference = transform([40.0; 3], [0.0; 3]);
        let placement = RigidPlacement::new([0.0, 0.0, 0.0, 1.0], [400.0, -80.0, 0.0]).unwrap();
        let layer = LayerTransformValue {
            placement,
            ..transform([40.0; 3], [0.0; 3])
        };
        let matrix = [[40.0, 0.0, 0.0, 400.0], [0.0, 40.0, 0.0, -80.0], [0.0, 0.0, 40.0, 0.0]];
        let mapping = WarpMapping::new(reference, layer, matrix, (0, 1, 2), 0.5).unwrap();
        let field = field();
        let pane = [60.5, 40.5];
        let phys = mapping.physical(pane);
        let d = field.displacement([phys[0], phys[1]]);
        assert!(d[0].abs() > 1.0 && d[1].abs() > 1.0);
        let voxel = mapping.sample_voxel(pane, Some(&field));
        let expected = [(phys[0] + d[0] + 20.0) / 40.0, (phys[1] + d[1] + 20.0) / 40.0];
        assert!((voxel[0] - expected[0]).abs() < 1e-9, "{voxel:?} {expected:?}");
        assert!((voxel[1] - expected[1]).abs() < 1e-9);
    }

    #[test]
    fn planned_boxes_cover_every_sampled_pixel_and_crop_the_thin_axis() {
        let reference = transform([40.0; 3], [0.0; 3]);
        let layer = transform([40.0; 3], [0.0; 3]);
        let matrix = [[40.0, 0.0, 0.0, 0.0], [0.0, 40.0, 0.0, 0.0], [0.0, 0.0, 40.0, 0.0]];
        let field = field();
        for (axes, cut) in [((0, 1, 2), 20.5), ((0, 2, 1), 51.5), ((1, 2, 0), 47.5)] {
            let mapping = WarpMapping::new(reference, layer, matrix, axes, cut).unwrap();
            let dims = [100, 110, 64];
            let chunks = [32, 32, 16];
            let bounds = [0.0, 0.0, 120.0, 120.0];
            let plans = plan_warp_boxes(&mapping, Some(&field), None, bounds, dims, chunks, 4096).unwrap();
            // Planning against only the quantised bound must cover the same pixels.
            let bounded = plan_warp_boxes(&mapping, None, planning_margin(&field), bounds, dims, chunks, 4096).unwrap();
            for row in 0..240 {
                for column in 0..240 {
                    let pane = [column as f64 * 0.5 + 0.25, row as f64 * 0.5 + 0.25];
                    let voxel = mapping.sample_voxel(pane, Some(&field)).map(f64::floor);
                    if (0..3).any(|d| voxel[d] < 0.0 || voxel[d] >= f64::from(dims[d])) {
                        continue;
                    }
                    let covered = plans.iter().any(|plan| {
                        (0..3).all(|d| {
                            voxel[d] >= f64::from(plan.voxel_box[d])
                                && voxel[d] < f64::from(plan.voxel_box[d + 3])
                        }) && pane[0] >= plan.pane_bounds[0]
                            && pane[0] <= plan.pane_bounds[2]
                            && pane[1] >= plan.pane_bounds[1]
                            && pane[1] <= plan.pane_bounds[3]
                    });
                    assert!(covered, "{axes:?} pane {pane:?} voxel {voxel:?}");
                    let covered = bounded.iter().any(|plan| {
                        (0..3).all(|d| {
                            voxel[d] >= f64::from(plan.voxel_box[d])
                                && voxel[d] < f64::from(plan.voxel_box[d + 3])
                        }) && pane[0] >= plan.pane_bounds[0]
                            && pane[0] <= plan.pane_bounds[2]
                            && pane[1] >= plan.pane_bounds[1]
                            && pane[1] <= plan.pane_bounds[3]
                    });
                    assert!(covered, "bounded {axes:?} pane {pane:?} voxel {voxel:?}");
                }
            }
            let thin = axes.2;
            assert!(plans.iter().all(|plan| plan.voxel_box[thin + 3] - plan.voxel_box[thin] <= 16));
        }
    }

    #[test]
    fn crop_extracts_x_fastest_sub_box() {
        let extent = [4, 3, 2];
        let words = (0..24).collect::<Vec<u32>>();
        let out = crop_chunk_words(&words, [8, 0, 0], extent, [9, 1, 1, 11, 3, 2]).unwrap();
        assert_eq!(out, vec![17, 18, 21, 22]);
    }
}
