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
    bspline_basis, bspline_weights, BSplineDisplacementV1, LayerTransformValue,
    BSPLINE_MAX_JACOBIAN_ENTRY,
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
/// `micrometres` along every displaced physical axis (two or three). Planning against a quantised bound
/// keeps the planned resources valid while knots move within that bound, so an edit is only a
/// control-grid upload.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WarpMargin {
    pub axes: [Option<usize>; 3],
    pub micrometres: f64,
}

impl WarpMargin {
    fn axes(&self) -> impl Iterator<Item = usize> + '_ {
        self.axes.iter().flatten().copied()
    }
}

/// Quantised planning bound for a field: the largest control magnitude rounded up to a whole
/// quantum plus one spare quantum (the B-spline is a convex combination of controls).
pub(crate) fn planning_margin(field: &BSplineDisplacementV1) -> Option<WarpMargin> {
    const QUANTUM_UM: f64 = 64.0;
    let axes = field.field_axes().ok()?;
    let [a, b, c] = field.max_abs_control3();
    let bound = (a.max(b).max(c) / QUANTUM_UM).ceil() * QUANTUM_UM + QUANTUM_UM;
    Some(WarpMargin {
        axes: std::array::from_fn(|d| axes.get(d).copied()),
        micrometres: bound,
    })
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
pub(crate) fn plan_warp_boxes(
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
        std::array::from_fn(|d| {
            margin.micrometres
                * margin.axes().map(|axis| mapping.vox_linear[d][axis].abs()).sum::<f64>()
        })
    });
    let counts: [u32; 3] =
        std::array::from_fn(|d| dimensions[d].div_ceil(chunk_shape[d]));
    // A box's pane footprint is where its voxels can be *sampled from*; with a displacement of
    // up to `margin` the sampling pane point may be that far from the undisplaced one.
    let pane_margin: [f64; 2] = margin.map_or([0.0; 2], |margin| {
        let length = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
        [
            margin.micrometres * (margin.axes().count() as f64).sqrt() / length(mapping.phys_h),
            margin.micrometres * (margin.axes().count() as f64).sqrt() / length(mapping.phys_v),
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

/// [`solve_knot`] for a knot `[j, i, k]` of a field with two or three axes: the knot's
/// coefficients are solved so that its tissue is displayed at `target` (along the field axes),
/// then clamped into the fold-safe interval. Returns the field and whether it was clamped.
pub(crate) fn solve_knot3_fold_safe(
    start: &BSplineDisplacementV1,
    knot: newvolim_protocol::KnotIndex,
    target: [f64; 3],
) -> (BSplineDisplacementV1, bool) {
    let dims = start.dims();
    let position = start.knot_position3(knot);
    let weight = (0..dims)
        .map(|d| bspline_basis((target[d] - start.origin_um[d]) / start.spacing_um[d] - knot[d] as f64))
        .product::<f64>()
        .max(0.05);
    let current = start.displacement3(target);
    let control = start.control3(knot);
    let proposed: [f64; 3] = std::array::from_fn(|c| {
        if c < dims {
            control[c] + (position[c] - target[c] - current[c]) / weight
        } else {
            0.0
        }
    });
    let (value, clamped) = start.clamp_control_fold_safe3(knot, proposed);
    let mut field = start.clone();
    field.set_control3(knot, value);
    (field, clamped)
}

/// New control grid in which knot `(i, j)`'s tissue is displayed exactly at `target`: solve
/// `target + D(target) = knot` for that single control point (`D` is linear in it).
pub(crate) fn solve_knot(
    start: &BSplineDisplacementV1,
    i: usize,
    j: usize,
    target: [f64; 2],
) -> BSplineDisplacementV1 {
    let knot = start.knot_position(i, j);
    let tx = (target[0] - start.origin_um[0]) / start.spacing_um[0] - j as f64;
    let ty = (target[1] - start.origin_um[1]) / start.spacing_um[1] - i as f64;
    // Far from its own knot a control point barely moves the target; keep the step bounded.
    let weight = (bspline_basis(tx) * bspline_basis(ty)).max(0.05);
    let current = start.displacement(target);
    let wanted = [knot[0] - target[0], knot[1] - target[1]];
    let control = start.control(i, j);
    let mut field = start.clone();
    field.set_control(
        i,
        j,
        [
            control[0] + (wanted[0] - current[0]) / weight,
            control[1] + (wanted[1] - current[1]) / weight,
        ],
    );
    field
}

/// [`solve_knot`], then clamp the knot's coefficients (both components) into the interval its
/// four neighbours allow under the fold limit, so the knot stops following the pointer there.
/// Returns the field and whether the solve was clamped.
pub(crate) fn solve_knot_fold_safe(
    start: &BSplineDisplacementV1,
    i: usize,
    j: usize,
    target: [f64; 2],
) -> (BSplineDisplacementV1, bool) {
    let mut field = solve_knot(start, i, j, target);
    let (value, clamped) = start.clamp_control_fold_safe(i, j, field.control(i, j));
    field.set_control(i, j, value);
    (field, clamped)
}

/// A rigid motion of knot positions in the field's `(axes[0], axes[1])` physical plane: rotate by
/// `angle` (radians, counter-clockwise from axis 0 towards axis 1) about `pivot`, then translate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct KnotMotion {
    pub translate: [f64; 2],
    pub angle: f64,
    pub pivot: [f64; 2],
}

impl KnotMotion {
    pub(crate) const IDENTITY: Self = Self {
        translate: [0.0, 0.0],
        angle: 0.0,
        pivot: [0.0, 0.0],
    };

    /// The motion applied by `fraction` of its translation and angle.
    pub(crate) fn apply(&self, p: [f64; 2], fraction: f64) -> [f64; 2] {
        let (sin, cos) = (self.angle * fraction).sin_cos();
        let d = [p[0] - self.pivot[0], p[1] - self.pivot[1]];
        [
            self.pivot[0] + cos * d[0] - sin * d[1] + fraction * self.translate[0],
            self.pivot[1] + sin * d[0] + cos * d[1] + fraction * self.translate[1],
        ]
    }
}

/// New control grid in which each selected knot's tissue is displayed at its target, solving the
/// selected coefficients only (unselected ones are unchanged). The conditions
/// `D(target_k) = knot_k - target_k` are linear in the coefficients: a sparse collocation system
/// (at most 16 taps per row) solved per component by conjugate gradients on the normal equations,
/// with a tiny ridge towards the current values so coefficients without a condition stay put.
pub(crate) fn solve_knots(
    start: &BSplineDisplacementV1,
    selected: &[(usize, usize)],
    targets: &[[f64; 2]],
) -> BSplineDisplacementV1 {
    let mut field = start.clone();
    if selected.is_empty() || selected.len() != targets.len() {
        return field;
    }
    let column: std::collections::HashMap<(usize, usize), usize> = selected
        .iter()
        .enumerate()
        .map(|(column, knot)| (*knot, column))
        .collect();
    let (ny, nx) = (start.ny() as i64, start.nx() as i64);
    // Sparse rows: (column, weight) of every selected coefficient in each target's support.
    let mut rows: Vec<Vec<(usize, f64)>> = Vec::with_capacity(targets.len());
    let mut rhs = [Vec::with_capacity(targets.len()), Vec::with_capacity(targets.len())];
    for (&(i, j), target) in selected.iter().zip(targets) {
        let (j0, wx) = bspline_weights((target[0] - start.origin_um[0]) / start.spacing_um[0]);
        let (i0, wy) = bspline_weights((target[1] - start.origin_um[1]) / start.spacing_um[1]);
        let mut row = Vec::with_capacity(16);
        let mut selected_part = [0.0; 2];
        for (a, weight_y) in wy.iter().enumerate() {
            let ii = i0 + a as i64;
            if !(0..ny).contains(&ii) {
                continue;
            }
            for (b, weight_x) in wx.iter().enumerate() {
                let jj = j0 + b as i64;
                if !(0..nx).contains(&jj) {
                    continue;
                }
                if let Some(&c) = column.get(&(ii as usize, jj as usize)) {
                    let weight = weight_y * weight_x;
                    row.push((c, weight));
                    let value = start.control(ii as usize, jj as usize);
                    selected_part[0] += weight * value[0];
                    selected_part[1] += weight * value[1];
                }
            }
        }
        let knot = start.knot_position(i, j);
        let total = start.displacement(*target);
        for component in 0..2 {
            let fixed = total[component] - selected_part[component];
            rhs[component].push(knot[component] - target[component] - fixed);
        }
        rows.push(row);
    }
    let n = selected.len();
    let ridge = 1e-9;
    for component in 0..2 {
        let x0: Vec<f64> = selected.iter().map(|&(i, j)| start.control(i, j)[component]).collect();
        let apply = |x: &[f64]| -> Vec<f64> {
            // (A^T A + ridge I) x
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
        for (&(i, j), value) in selected.iter().zip(x) {
            field.ctrl_um.set(component, 0, i, j, value);
        }
    }
    field
}

/// Whether every neighbour pair touching a selected knot satisfies the fold limit, or (for a
/// loaded grid that already exceeds it) is no worse than in `start`.
fn selection_fold_ok(
    start: &BSplineDisplacementV1,
    field: &BSplineDisplacementV1,
    selected: &[(usize, usize)],
) -> bool {
    selected.iter().all(|&(i, j)| {
        let (i, j) = (i as i64, j as i64);
        [
            ((i, j - 1), field.spacing_um[0]),
            ((i, j + 1), field.spacing_um[0]),
            ((i - 1, j), field.spacing_um[1]),
            ((i + 1, j), field.spacing_um[1]),
        ]
        .iter()
        .all(|&((k, l), spacing)| {
            (0..2).all(|component| {
                let now = field.coefficient_or_zero(component, i, j)
                    - field.coefficient_or_zero(component, k, l);
                let before = start.coefficient_or_zero(component, i, j)
                    - start.coefficient_or_zero(component, k, l);
                let limit = field.base_fold_limit() * spacing;
                now.abs() <= limit * (1.0 + 1e-9) || now.abs() <= before.abs() * (1.0 + 1e-9)
            })
        })
    })
}

/// Move the selected knots by `motion` (their tissue goes from `displayed` to the moved
/// positions) as far as the fold limit allows: the whole gesture is scaled back by bisection on
/// its fraction, so the selection stops coherently at the limit. Returns the field and the
/// fraction of the motion that was applied (1 = not limited).
pub(crate) fn move_knots_fold_safe(
    start: &BSplineDisplacementV1,
    selected: &[(usize, usize)],
    displayed: &[[f64; 2]],
    motion: KnotMotion,
) -> (BSplineDisplacementV1, f64) {
    let tolerance = 1e-3 * start.spacing_um[0].min(start.spacing_um[1]);
    // A fraction is feasible when the solve lands every selected knot on its target (targets far
    // outside the selected coefficients' support cannot be reached) and the grid cannot fold.
    let attempt = |fraction: f64| {
        let targets: Vec<[f64; 2]> = displayed
            .iter()
            .map(|point| motion.apply(*point, fraction))
            .collect();
        let field = solve_knots(start, selected, &targets);
        let reached = selected.iter().zip(&targets).all(|(&(i, j), target)| {
            let knot = field.knot_position(i, j);
            let d = field.displacement(*target);
            (target[0] + d[0] - knot[0]).hypot(target[1] + d[1] - knot[1]) <= tolerance
        });
        let feasible = reached && selection_fold_ok(start, &field, selected);
        (field, feasible)
    };
    let (full, feasible) = attempt(1.0);
    if feasible {
        return (full, 1.0);
    }
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    for _ in 0..24 {
        let middle = 0.5 * (low + high);
        if attempt(middle).1 {
            low = middle;
        } else {
            high = middle;
        }
    }
    (attempt(low).0, low)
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

/// [`solve_knots`] for fields with two or three axes: the coefficients of `knots` (only) are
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

    #[test]
    fn three_axis_knot_solve_lands_the_tissue_and_respects_the_limit() {
        let flat = BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [8000.0, 8000.0], [2000.0, 2000.0]);
        let field = flat.with_added_axis(2, 0.0, 3000.0, 1000.0).unwrap();
        let knot = [3, 2, 2];
        let position = field.knot_position3(knot);
        let target = [position[0] + 60.0, position[1] - 40.0, position[2] + 30.0];
        let (moved, clamped) = solve_knot3_fold_safe(&field, knot, target);
        assert!(!clamped);
        let shown = displayed_position3(&moved, position);
        for c in 0..3 {
            assert!((shown[c] - target[c]).abs() < 1e-3, "{shown:?} vs {target:?}");
        }
        let (far, clamped) = solve_knot3_fold_safe(&field, knot, [position[0] + 9000.0, position[1], position[2]]);
        assert!(clamped && !far.exceeds_fold_limit());
    }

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

    fn block(i0: usize, j0: usize, rows: usize, columns: usize) -> Vec<(usize, usize)> {
        (i0..i0 + rows).flat_map(|i| (j0..j0 + columns).map(move |j| (i, j))).collect()
    }

    fn displayed(field: &BSplineDisplacementV1, knots: &[(usize, usize)]) -> Vec<[f64; 2]> {
        knots
            .iter()
            .map(|&(i, j)| displayed_position_precise(field, field.knot_position(i, j)))
            .collect()
    }

    fn displayed_position_precise(field: &BSplineDisplacementV1, p: [f64; 2]) -> [f64; 2] {
        let mut x = p;
        for _ in 0..60 {
            let d = field.displacement(x);
            x = [p[0] - d[0], p[1] - d[1]];
        }
        x
    }

    #[test]
    fn multi_knot_translate_and_rotate_land_every_selected_knot_on_its_target() {
        let start = test_field();
        let selected = block(3, 4, 3, 2);
        let before = displayed(&start, &selected);
        let pivot = [before.iter().map(|p| p[0]).sum::<f64>() / 6.0, before.iter().map(|p| p[1]).sum::<f64>() / 6.0];
        for motion in [
            KnotMotion { translate: [120.0, -80.0], angle: 0.0, pivot },
            KnotMotion { translate: [0.0, 0.0], angle: 3f64.to_radians(), pivot },
        ] {
            let (field, fraction) = move_knots_fold_safe(&start, &selected, &before, motion);
            assert_eq!(fraction, 1.0);
            let after = displayed(&field, &selected);
            for (point, moved) in before.iter().zip(&after) {
                let target = motion.apply(*point, 1.0);
                assert!((moved[0] - target[0]).hypot(moved[1] - target[1]) < 1e-6, "{moved:?} vs {target:?}");
            }
            // Unselected coefficients are unchanged.
            for i in 0..start.ny() {
                for j in 0..start.nx() {
                    if !selected.contains(&(i, j)) {
                        assert_eq!(field.control(i, j), start.control(i, j));
                    }
                }
            }
        }
    }

    #[test]
    fn single_knot_motion_matches_the_single_knot_solve() {
        let start = test_field();
        let knot = [(4, 5)];
        let before = displayed(&start, &knot);
        let target = [before[0][0] + 50.0, before[0][1] + 20.0];
        let motion = KnotMotion { translate: [50.0, 20.0], angle: 0.0, pivot: before[0] };
        let (field, fraction) = move_knots_fold_safe(&start, &knot, &before, motion);
        assert_eq!(fraction, 1.0);
        let single = solve_knot(&start, 4, 5, target);
        let difference = (field.control(4, 5)[0] - single.control(4, 5)[0])
            .hypot(field.control(4, 5)[1] - single.control(4, 5)[1]);
        assert!(difference < 1e-6, "{difference}");
    }

    #[test]
    fn a_large_motion_stops_at_the_fold_limit() {
        let start = test_field();
        let selected = block(2, 2, 2, 3);
        let before = displayed(&start, &selected);
        let motion = KnotMotion { translate: [600.0, 0.0], angle: 0.0, pivot: before[0] };
        let (field, fraction) = move_knots_fold_safe(&start, &selected, &before, motion);
        assert!(fraction > 0.0 && fraction < 1.0, "{fraction}");
        assert!(!field.exceeds_fold_limit(), "{:?}", field.fold_violations().first());
        assert!(field.max_jacobian_entry() > 0.99 * BSPLINE_MAX_JACOBIAN_ENTRY);
        // Far beyond the selected coefficients' reach the motion is limited too, never faked.
        let far = KnotMotion { translate: [5_000.0, 0.0], angle: 0.0, pivot: before[0] };
        let (_, far_fraction) = move_knots_fold_safe(&start, &selected, &before, far);
        assert!(far_fraction < 0.2, "{far_fraction}");
        // The selection still moved rigidly, by the achieved fraction.
        let after = displayed(&field, &selected);
        for (point, moved) in before.iter().zip(&after) {
            let target = motion.apply(*point, fraction);
            assert!((moved[0] - target[0]).hypot(moved[1] - target[1]) < 1e-6);
        }
    }

    #[test]
    fn fold_safe_knot_solve_stops_at_the_limit() {
        let start = BSplineDisplacementV1::zero_covering(
            [0, 1],
            [0.0, 0.0],
            [8000.0, 8000.0],
            [2000.0, 2000.0],
        );
        let knot = start.knot_position(3, 3);
        // A short drag is solved exactly and not clamped.
        let (small, clamped) = solve_knot_fold_safe(&start, 3, 3, [knot[0] + 100.0, knot[1]]);
        assert!(!clamped);
        assert_eq!(small, solve_knot(&start, 3, 3, [knot[0] + 100.0, knot[1]]));
        // A long drag is clamped to the neighbour limit and the grid cannot fold.
        let (large, clamped) = solve_knot_fold_safe(&start, 3, 3, [knot[0] + 9000.0, knot[1] - 7000.0]);
        assert!(clamped);
        let limit = newvolim_protocol::BSPLINE_MAX_JACOBIAN_ENTRY * 2000.0;
        assert_eq!(large.control(3, 3), [-limit, limit]);
        assert!(!large.exceeds_fold_limit());
    }

    #[test]
    fn solved_knot_lands_its_tissue_under_the_target() {
        let mut field = BSplineDisplacementV1::zero_covering(
            [0, 1],
            [0.0, 0.0],
            [16000.0, 16000.0],
            [8000.0, 8000.0],
        );
        field.ctrl_um.set(0, 0, 2, 1, 50.0);
        let (i, j) = (2, 2);
        let knot = field.knot_position(i, j);
        let target = [knot[0] - 130.0, knot[1] + 70.0];
        let solved = solve_knot(&field, i, j, target);
        let d = solved.displacement(target);
        assert!((target[0] + d[0] - knot[0]).abs() < 1e-9);
        assert!((target[1] + d[1] - knot[1]).abs() < 1e-9);
        let shown = displayed_position(&solved, knot);
        assert!((shown[0] - target[0]).abs() < 1e-3 && (shown[1] - target[1]).abs() < 1e-3);
        // Only that control point changed.
        let changed = (0..field.ny())
            .flat_map(|i| (0..field.nx()).map(move |j| (i, j)))
            .filter(|&(i, j)| solved.control(i, j) != field.control(i, j))
            .collect::<Vec<_>>();
        assert_eq!(changed, vec![(i, j)]);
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
