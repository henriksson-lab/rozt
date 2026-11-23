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

use newvolim_protocol::{bspline_basis, BSplineDisplacementV1, LayerTransformValue};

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
            if let Ok([a, b]) = field.axis_indices() {
                let d = field.displacement([physical[a], physical[b]]);
                physical[a] += d[0];
                physical[b] += d[1];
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
/// `micrometres` along the two displaced physical axes. Planning against a quantised bound
/// keeps the planned resources valid while knots move within that bound, so an edit is only a
/// control-grid upload.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WarpMargin {
    pub axes: [usize; 2],
    pub micrometres: f64,
}

/// Quantised planning bound for a field: the largest control magnitude rounded up to a whole
/// quantum plus one spare quantum (the B-spline is a convex combination of controls).
pub(crate) fn planning_margin(field: &BSplineDisplacementV1) -> Option<WarpMargin> {
    const QUANTUM_UM: f64 = 64.0;
    let axes = field.axis_indices().ok()?;
    let [a, b] = field.max_abs_control();
    let bound = (a.max(b) / QUANTUM_UM).ceil() * QUANTUM_UM + QUANTUM_UM;
    Some(WarpMargin {
        axes,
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
                * (mapping.vox_linear[d][margin.axes[0]].abs()
                    + mapping.vox_linear[d][margin.axes[1]].abs())
        })
    });
    let counts: [u32; 3] =
        std::array::from_fn(|d| dimensions[d].div_ceil(chunk_shape[d]));
    // A box's pane footprint is where its voxels can be *sampled from*; with a displacement of
    // up to `margin` the sampling pane point may be that far from the undisplaced one.
    let pane_margin: [f64; 2] = margin.map_or([0.0; 2], |margin| {
        let length = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
        [
            margin.micrometres * std::f64::consts::SQRT_2 / length(mapping.phys_h),
            margin.micrometres * std::f64::consts::SQRT_2 / length(mapping.phys_v),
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

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::RigidPlacement;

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
        field.ctrl_um[0][2][1] = 50.0;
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
        field.ctrl_um[0][3][3] = 120.0;
        field.ctrl_um[1][2][4] = -80.0;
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
