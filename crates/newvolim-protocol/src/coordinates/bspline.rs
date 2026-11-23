//! Uniform cubic B-spline displacement of one image layer (`bspline_displacement_v1`).
//!
//! The interchange document is deliberately snake_case and independent of ROZT's camelCase wire
//! conventions so that the same JSON is written by the stitching pipeline, stored beside a
//! dataset, carried in layer summaries, saved in shared views and read back by Python.
//!
//! Semantics (see `BSPLINE_TRANSFORM_LAYERS.md`): the content shown at layer-physical point `p`
//! is sampled from the layer at `p + D(p)`, where
//!
//! ```text
//! t_a = (p_a - origin_um[0]) / spacing_um[0]          (a = axes[0], normally x)
//! t_b = (p_b - origin_um[1]) / spacing_um[1]          (b = axes[1], normally y)
//! D(p) = sum_{i<ny, j<nx} B3(t_a - j) B3(t_b - i) ctrl_um[:, i, j]
//! ```
//!
//! `B3` is the centred uniform cubic B-spline. Control points outside the stored grid are zero.
//! The layer-physical frame is the layer's own NGFF physical coordinate system (level-0 voxel
//! `i` centre at `translation + i * scale`) before ROZT's rigid instance placement.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const BSPLINE_DISPLACEMENT_V1: &str = "bspline_displacement_v1";
pub const BSPLINE_FRAME_LAYER_PHYSICAL_UM: &str = "layer_physical_um";
pub const BSPLINE_BASIS_UNIFORM_CUBIC: &str = "uniform_cubic_bspline";
/// Upper bound on stored control points; it keeps a shader texture and SVG overlay small.
pub const BSPLINE_MAX_CONTROL_POINTS: usize = 256 * 256;
/// Fold limit for edited fields (`L_ENTRY`): every neighbour coefficient difference, divided by
/// the knot spacing along that neighbour direction, must be at most this. It bounds every
/// Jacobian entry `|dD_i/dx_j|` (the derivative of a cubic B-spline is a quadratic B-spline of
/// coefficient differences, whose weights sum to at most one), so `||J||_2 <= ||J||_F <= 0.5` and
/// `x -> x + D(x)` is injective with margin. Control points outside the grid count as zero.
pub const BSPLINE_MAX_JACOBIAN_ENTRY: f64 = 0.25;

/// One neighbour pair of a control grid that exceeds [`BSPLINE_MAX_JACOBIAN_ENTRY`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BSplineFoldViolation {
    pub component: usize,
    /// `(i, j)` knots; one may lie just outside the grid (its coefficient is zero).
    pub knots: [(i64, i64); 2],
    /// `|c_a - c_b| / spacing` along the pair's direction.
    pub ratio: f64,
}

fn within_fold_limit(difference: f64, spacing: f64) -> bool {
    let limit = BSPLINE_MAX_JACOBIAN_ENTRY * spacing;
    difference.abs() <= limit + 1e-9 * limit.max(1.0)
}

fn default_frame() -> String {
    BSPLINE_FRAME_LAYER_PHYSICAL_UM.into()
}
fn default_axes() -> Vec<String> {
    vec!["x".into(), "y".into()]
}
fn default_basis() -> String {
    BSPLINE_BASIS_UNIFORM_CUBIC.into()
}
fn default_knot_origin_offset() -> i32 {
    -1
}

/// The interchange document. Unknown keys are preserved verbatim so that a producer may extend
/// the format additively (provenance, fit scores, ...) and still receive them back.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct BSplineDisplacementV1 {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default = "default_frame")]
    pub frame: String,
    #[serde(default = "default_axes")]
    pub axes: Vec<String>,
    pub origin_um: [f64; 2],
    pub spacing_um: [f64; 2],
    /// `[ny, nx]`: rows follow `axes[1]`, columns follow `axes[0]`.
    pub shape: [u32; 2],
    /// `[2][ny][nx]` displacement components along `axes[0]` and `axes[1]`, micrometres.
    pub ctrl_um: Vec<Vec<Vec<f64>>>,
    #[serde(default = "default_basis")]
    pub basis: String,
    #[serde(default = "default_knot_origin_offset")]
    pub knot_origin_offset: i32,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Cubic B-spline weights for control indices `floor(t)-1 ..= floor(t)+2`.
pub fn bspline_weights(t: f64) -> (i64, [f64; 4]) {
    let base = t.floor();
    let f = t - base;
    let f2 = f * f;
    let f3 = f2 * f;
    (
        base as i64 - 1,
        [
            (1.0 - f).powi(3) / 6.0,
            (3.0 * f3 - 6.0 * f2 + 4.0) / 6.0,
            (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) / 6.0,
            f3 / 6.0,
        ],
    )
}

/// Centred uniform cubic B-spline basis with support `[-2, 2]`.
pub fn bspline_basis(u: f64) -> f64 {
    let a = u.abs();
    if a < 1.0 {
        2.0 / 3.0 - a * a + 0.5 * a * a * a
    } else if a < 2.0 {
        (2.0 - a).powi(3) / 6.0
    } else {
        0.0
    }
}

fn axis_index(name: &str) -> Option<usize> {
    match name {
        "x" => Some(0),
        "y" => Some(1),
        "z" => Some(2),
        _ => None,
    }
}

impl BSplineDisplacementV1 {
    /// A zero field covering `[min, max]` (physical, along the two axes) with one spare knot
    /// outside each edge so the full cubic support is editable.
    pub fn zero_covering(axes: [usize; 2], min: [f64; 2], max: [f64; 2], spacing: [f64; 2]) -> Self {
        let names = ["x", "y", "z"];
        let count = |d: usize| (((max[d] - min[d]) / spacing[d]).ceil().max(0.0) as usize) + 3;
        let (nx, ny) = (count(0), count(1));
        Self {
            kind: BSPLINE_DISPLACEMENT_V1.into(),
            frame: default_frame(),
            axes: vec![names[axes[0]].into(), names[axes[1]].into()],
            origin_um: [min[0] - spacing[0], min[1] - spacing[1]],
            spacing_um: spacing,
            shape: [ny as u32, nx as u32],
            ctrl_um: vec![vec![vec![0.0; nx]; ny]; 2],
            basis: default_basis(),
            knot_origin_offset: -1,
            extra: Default::default(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.kind != BSPLINE_DISPLACEMENT_V1 {
            return Err(format!("deformation type must be {BSPLINE_DISPLACEMENT_V1}"));
        }
        if self.frame != BSPLINE_FRAME_LAYER_PHYSICAL_UM {
            return Err(format!("unsupported deformation frame {:?}", self.frame));
        }
        if self.basis != BSPLINE_BASIS_UNIFORM_CUBIC {
            return Err(format!("unsupported deformation basis {:?}", self.basis));
        }
        if self.knot_origin_offset != -1 {
            return Err("only knot_origin_offset -1 is supported".into());
        }
        self.axis_indices()?;
        if self
            .origin_um
            .iter()
            .chain(&self.spacing_um)
            .any(|value| !value.is_finite())
            || self.spacing_um.iter().any(|value| *value <= 0.0)
        {
            return Err("origin_um must be finite and spacing_um positive".into());
        }
        let [ny, nx] = self.shape.map(|value| value as usize);
        if ny == 0 || nx == 0 || ny.saturating_mul(nx) > BSPLINE_MAX_CONTROL_POINTS {
            return Err(format!(
                "control grid shape must be nonempty with at most {BSPLINE_MAX_CONTROL_POINTS} points"
            ));
        }
        if self.ctrl_um.len() != 2
            || self.ctrl_um.iter().any(|plane| {
                plane.len() != ny
                    || plane
                        .iter()
                        .any(|row| row.len() != nx || row.iter().any(|v| !v.is_finite()))
            })
        {
            return Err("ctrl_um must be a finite [2][ny][nx] array matching shape".into());
        }
        Ok(())
    }

    /// Scene axis indices (`x` = 0, `y` = 1, `z` = 2) of the two displaced/parameter axes.
    pub fn axis_indices(&self) -> Result<[usize; 2], String> {
        let [Some(a), Some(b)] = [
            self.axes.first().and_then(|name| axis_index(name)),
            self.axes.get(1).and_then(|name| axis_index(name)),
        ] else {
            return Err("deformation axes must name two of x, y, z".into());
        };
        if self.axes.len() != 2 || a == b {
            return Err("deformation axes must name two distinct axes".into());
        }
        Ok([a, b])
    }

    pub fn ny(&self) -> usize {
        self.shape[0] as usize
    }

    pub fn nx(&self) -> usize {
        self.shape[1] as usize
    }

    pub fn control(&self, i: usize, j: usize) -> [f64; 2] {
        [self.ctrl_um[0][i][j], self.ctrl_um[1][i][j]]
    }

    pub fn set_control(&mut self, i: usize, j: usize, value: [f64; 2]) {
        self.ctrl_um[0][i][j] = value[0];
        self.ctrl_um[1][i][j] = value[1];
    }

    /// Physical position of knot `(i, j)` along `(axes[0], axes[1])`.
    pub fn knot_position(&self, i: usize, j: usize) -> [f64; 2] {
        [
            self.origin_um[0] + j as f64 * self.spacing_um[0],
            self.origin_um[1] + i as f64 * self.spacing_um[1],
        ]
    }

    /// Displacement at physical `(p_a, p_b)` along `(axes[0], axes[1])`, micrometres.
    pub fn displacement(&self, p: [f64; 2]) -> [f64; 2] {
        let (j0, wx) = bspline_weights((p[0] - self.origin_um[0]) / self.spacing_um[0]);
        let (i0, wy) = bspline_weights((p[1] - self.origin_um[1]) / self.spacing_um[1]);
        let (ny, nx) = (self.ny() as i64, self.nx() as i64);
        let mut out = [0.0; 2];
        for (a, wa) in wy.iter().enumerate() {
            let i = i0 + a as i64;
            if !(0..ny).contains(&i) {
                continue;
            }
            for (b, wb) in wx.iter().enumerate() {
                let j = j0 + b as i64;
                if !(0..nx).contains(&j) {
                    continue;
                }
                let w = wa * wb;
                out[0] += w * self.ctrl_um[0][i as usize][j as usize];
                out[1] += w * self.ctrl_um[1][i as usize][j as usize];
            }
        }
        out
    }

    /// Bound on `|D|` per component; the cubic weights are a partition of unity.
    pub fn max_abs_control(&self) -> [f64; 2] {
        let max = |plane: &Vec<Vec<f64>>| {
            plane
                .iter()
                .flatten()
                .fold(0.0_f64, |acc, value| acc.max(value.abs()))
        };
        [max(&self.ctrl_um[0]), max(&self.ctrl_um[1])]
    }

    /// Coefficient `component` at `(i, j)`, zero outside the stored grid.
    pub fn coefficient_or_zero(&self, component: usize, i: i64, j: i64) -> f64 {
        if (0..self.ny() as i64).contains(&i) && (0..self.nx() as i64).contains(&j) {
            self.ctrl_um[component][i as usize][j as usize]
        } else {
            0.0
        }
    }

    /// Every neighbour pair `((i, j), (i', j'), spacing)` along both grid directions, including
    /// pairs with the implicit zero knot just outside the grid.
    fn neighbour_pairs(&self) -> impl Iterator<Item = ((i64, i64), (i64, i64), f64)> + '_ {
        let (ny, nx) = (self.ny() as i64, self.nx() as i64);
        let along_a = (0..ny)
            .flat_map(move |i| (-1..nx).map(move |j| ((i, j), (i, j + 1), self.spacing_um[0])));
        let along_b = (0..nx)
            .flat_map(move |j| (-1..ny).map(move |i| ((i, j), (i + 1, j), self.spacing_um[1])));
        along_a.chain(along_b)
    }

    /// Largest `|c_k+1 - c_k| / spacing` over both components and grid directions: a bound on
    /// every Jacobian entry of `D`.
    pub fn max_jacobian_entry(&self) -> f64 {
        let mut max = 0.0_f64;
        for component in 0..2 {
            for ((i, j), (k, l), spacing) in self.neighbour_pairs() {
                let difference = self.coefficient_or_zero(component, i, j)
                    - self.coefficient_or_zero(component, k, l);
                max = max.max(difference.abs() / spacing);
            }
        }
        max
    }

    /// Whether the grid exceeds [`BSPLINE_MAX_JACOBIAN_ENTRY`] anywhere.
    pub fn exceeds_fold_limit(&self) -> bool {
        self.fold_violations().next().is_some()
    }

    /// Every neighbour pair that exceeds [`BSPLINE_MAX_JACOBIAN_ENTRY`].
    pub fn fold_violations(&self) -> impl Iterator<Item = BSplineFoldViolation> + '_ {
        (0..2).flat_map(move |component| {
            self.neighbour_pairs().filter_map(move |((i, j), (k, l), spacing)| {
                let difference = self.coefficient_or_zero(component, i, j)
                    - self.coefficient_or_zero(component, k, l);
                (!within_fold_limit(difference, spacing)).then(|| BSplineFoldViolation {
                    component,
                    knots: [(i, j), (k, l)],
                    ratio: difference.abs() / spacing,
                })
            })
        })
    }

    /// The interval of values for coefficient `component` at `(i, j)` that keeps its four
    /// neighbour differences within the fold limit, holding the neighbours fixed. When the
    /// neighbours already exceed the limit among themselves the interval is empty; the midpoint
    /// of the violated bounds (the value that minimises the largest violation) is returned
    /// as a degenerate interval.
    pub fn fold_safe_interval(&self, component: usize, i: usize, j: usize) -> [f64; 2] {
        let (i, j) = (i as i64, j as i64);
        let mut low = f64::NEG_INFINITY;
        let mut high = f64::INFINITY;
        for ((k, l), spacing) in [
            ((i, j - 1), self.spacing_um[0]),
            ((i, j + 1), self.spacing_um[0]),
            ((i - 1, j), self.spacing_um[1]),
            ((i + 1, j), self.spacing_um[1]),
        ] {
            let neighbour = self.coefficient_or_zero(component, k, l);
            let limit = BSPLINE_MAX_JACOBIAN_ENTRY * spacing;
            low = low.max(neighbour - limit);
            high = high.min(neighbour + limit);
        }
        if low <= high {
            [low, high]
        } else {
            let middle = 0.5 * (low + high);
            [middle, middle]
        }
    }

    /// Clamp a proposed control value for knot `(i, j)` (both components) into its
    /// [`fold_safe_interval`](Self::fold_safe_interval). Returns the value and whether it was
    /// changed.
    pub fn clamp_control_fold_safe(&self, i: usize, j: usize, value: [f64; 2]) -> ([f64; 2], bool) {
        let clamped: [f64; 2] = std::array::from_fn(|component| {
            let [low, high] = self.fold_safe_interval(component, i, j);
            value[component].clamp(low, high)
        });
        (clamped, clamped != value)
    }

    fn same_grid(&self, other: &Self) -> bool {
        self.axes == other.axes
            && self.origin_um == other.origin_um
            && self.spacing_um == other.spacing_um
            && self.shape == other.shape
    }

    /// Admit a submitted grid as an edit of `current`. Pairs exceeding the fold limit are
    /// tolerated only where they are unchanged from `current` or from the dataset `sidecar` (so
    /// a loaded field is never rewritten and Undo or Reset can restore it). Otherwise, if exactly
    /// one knot differs from `current`, that knot alone is clamped into its fold-safe interval;
    /// any other violation is an error. Returns the admitted grid and whether it was clamped.
    pub fn admit_edit(
        self,
        current: Option<&Self>,
        sidecar: Option<&Self>,
    ) -> Result<(Self, bool), String> {
        let unchanged_in = |reference: Option<&Self>, violation: &BSplineFoldViolation| {
            reference.is_some_and(|reference| {
                self.same_grid(reference)
                    && violation.knots.iter().all(|&(i, j)| {
                        reference.coefficient_or_zero(violation.component, i, j)
                            == self.coefficient_or_zero(violation.component, i, j)
                    })
            })
        };
        let violations: Vec<_> = self
            .fold_violations()
            .filter(|violation| {
                !unchanged_in(current, violation) && !unchanged_in(sidecar, violation)
            })
            .collect();
        let Some(first) = violations.first().copied() else {
            return Ok((self, false));
        };
        // A grid change (refine, extend, crop, coarsen) of a grid that already exceeds the limit
        // is admitted when it does not make the fold bound worse.
        if let Some(current) = current.filter(|current| !self.same_grid(current)) {
            if self.max_jacobian_entry() <= current.max_jacobian_entry() * (1.0 + 1e-9) {
                return Ok((self, false));
            }
        }
        let changed: Option<Vec<(usize, usize)>> = current
            .filter(|current| self.same_grid(current))
            .map(|current| {
                (0..self.ny())
                    .flat_map(|i| (0..self.nx()).map(move |j| (i, j)))
                    .filter(|&(i, j)| self.control(i, j) != current.control(i, j))
                    .collect()
            });
        if let Some([(i, j)]) = changed.as_deref() {
            let knot = (*i as i64, *j as i64);
            if violations.iter().all(|violation| violation.knots.contains(&knot)) {
                let (i, j) = (*i, *j);
                let mut admitted = self;
                let (value, _) = admitted.clamp_control_fold_safe(i, j, admitted.control(i, j));
                admitted.set_control(i, j, value);
                return Ok((admitted, true));
            }
        }
        let spacing = if first.knots[0].0 == first.knots[1].0 {
            self.spacing_um[0]
        } else {
            self.spacing_um[1]
        };
        Err(format!(
            "the deformation could fold: component {} differs by {:.1} um between knots {:?} and \
             {:?} ({:.3} of the {spacing} um knot spacing; the limit is {BSPLINE_MAX_JACOBIAN_ENTRY}). \
             Only a single-knot edit is clamped automatically.",
            first.component,
            first.ratio * spacing,
            first.knots[0],
            first.knots[1],
            first.ratio,
        ))
    }

    /// The same field on a grid with half the knot spacing (exact). Uniform cubic B-spline
    /// subdivision: `B3(t) = sum_k w_k B3(2t - k)` with `w = [1, 4, 6, 4, 1] / 8`, so fine
    /// coefficient `m` is `sum_j c_j w_(m - 2j)`. The fine grid starts one coarse spacing earlier
    /// and has `2n + 3` knots per axis, which covers the whole support.
    pub fn refined(&self) -> Self {
        const MASK: [f64; 5] = [0.125, 0.5, 0.75, 0.5, 0.125];
        let refine = |values: &[f64]| -> Vec<f64> {
            let n = values.len();
            (0..2 * n + 3)
                .map(|fine| {
                    let m = fine as i64 - 2;
                    values
                        .iter()
                        .enumerate()
                        .filter_map(|(j, value)| {
                            let k = m - 2 * j as i64;
                            (-2..=2).contains(&k).then(|| value * MASK[(k + 2) as usize])
                        })
                        .sum()
                })
                .collect()
        };
        let mut out = self.clone();
        out.origin_um = [self.origin_um[0] - self.spacing_um[0], self.origin_um[1] - self.spacing_um[1]];
        out.spacing_um = [0.5 * self.spacing_um[0], 0.5 * self.spacing_um[1]];
        let (ny, nx) = (self.ny(), self.nx());
        out.shape = [(2 * ny + 3) as u32, (2 * nx + 3) as u32];
        out.ctrl_um = self
            .ctrl_um
            .iter()
            .map(|plane| {
                let rows: Vec<Vec<f64>> = plane.iter().map(|row| refine(row)).collect();
                let columns: Vec<Vec<f64>> = (0..2 * nx + 3)
                    .map(|j| refine(&rows.iter().map(|row| row[j]).collect::<Vec<_>>()))
                    .collect();
                (0..2 * ny + 3)
                    .map(|i| columns.iter().map(|column| column[i]).collect())
                    .collect()
            })
            .collect();
        out
    }

    /// Add `margin` zero knots on every side (exact: knots outside the grid are zero anyway).
    pub fn extended(&self, margin: usize) -> Self {
        let mut out = self.clone();
        let (ny, nx) = (self.ny() + 2 * margin, self.nx() + 2 * margin);
        out.origin_um = [
            self.origin_um[0] - margin as f64 * self.spacing_um[0],
            self.origin_um[1] - margin as f64 * self.spacing_um[1],
        ];
        out.shape = [ny as u32, nx as u32];
        out.ctrl_um = self
            .ctrl_um
            .iter()
            .map(|plane| {
                (0..ny)
                    .map(|i| {
                        (0..nx)
                            .map(|j| {
                                let (i, j) = (i as i64 - margin as i64, j as i64 - margin as i64);
                                if (0..self.ny() as i64).contains(&i) && (0..self.nx() as i64).contains(&j) {
                                    plane[i as usize][j as usize]
                                } else {
                                    0.0
                                }
                            })
                            .collect()
                    })
                    .collect()
            })
            .collect();
        out
    }

    /// Remove `margin` knots from every side; `None` if nothing would remain. Exact only when the
    /// removed knots are zero: compare with [`max_difference`](Self::max_difference).
    pub fn cropped(&self, margin: usize) -> Option<Self> {
        let (ny, nx) = (self.ny().checked_sub(2 * margin)?, self.nx().checked_sub(2 * margin)?);
        if ny == 0 || nx == 0 {
            return None;
        }
        let mut out = self.clone();
        out.origin_um = [
            self.origin_um[0] + margin as f64 * self.spacing_um[0],
            self.origin_um[1] + margin as f64 * self.spacing_um[1],
        ];
        out.shape = [ny as u32, nx as u32];
        out.ctrl_um = self
            .ctrl_um
            .iter()
            .map(|plane| plane[margin..margin + ny].iter().map(|row| row[margin..margin + nx].to_vec()).collect())
            .collect();
        Some(out)
    }

    /// Physical extent `[min, max]` per axis where this field can be nonzero (knots outside the
    /// grid are zero, and the cubic support reaches two spacings beyond the outer knots).
    pub fn support(&self) -> [[f64; 2]; 2] {
        let n = [self.nx(), self.ny()];
        std::array::from_fn(|d| {
            [
                self.origin_um[d] - 2.0 * self.spacing_um[d],
                self.origin_um[d] + (n[d] as f64 + 1.0) * self.spacing_um[d],
            ]
        })
    }

    /// Sample positions per axis covering both fields' supports, `per_spacing` per finest spacing.
    fn shared_samples(&self, other: &Self, per_spacing: f64) -> [Vec<f64>; 2] {
        let (a, b) = (self.support(), other.support());
        std::array::from_fn(|d| {
            let low = a[d][0].min(b[d][0]);
            let high = a[d][1].max(b[d][1]);
            let step = self.spacing_um[d].min(other.spacing_um[d]) / per_spacing;
            let count = ((high - low) / step).ceil() as usize + 1;
            (0..count).map(|k| low + k as f64 * step).collect()
        })
    }

    /// Largest `|D_self - D_other|` (micrometres) on a dense sample grid over both supports.
    pub fn max_difference(&self, other: &Self) -> f64 {
        let [xs, ys] = self.shared_samples(other, 4.0);
        let mut max = 0.0_f64;
        for &y in &ys {
            for &x in &xs {
                let (a, b) = (self.displacement([x, y]), other.displacement([x, y]));
                max = max.max((a[0] - b[0]).abs()).max((a[1] - b[1]).abs());
            }
        }
        max
    }

    /// Least-squares fit of this field onto a grid with twice the knot spacing (tensor-product
    /// fit on a dense sample grid, solved separably per axis), then clamped into the fold limit
    /// knot by knot. Returns the coarse field and its largest deviation `max |delta D|`.
    pub fn coarsened(&self) -> (Self, f64) {
        let spacing = [2.0 * self.spacing_um[0], 2.0 * self.spacing_um[1]];
        let origin = [self.origin_um[0] - 2.0 * self.spacing_um[0], self.origin_um[1] - 2.0 * self.spacing_um[1]];
        let counts = [
            ((self.nx() + 3) as f64 / 2.0).ceil() as usize + 1,
            ((self.ny() + 3) as f64 / 2.0).ceil() as usize + 1,
        ];
        let mut template = self.clone();
        template.origin_um = origin;
        template.spacing_um = spacing;
        template.shape = [counts[1] as u32, counts[0] as u32];
        template.ctrl_um = vec![vec![vec![0.0; counts[0]]; counts[1]]; 2];
        let samples = self.shared_samples(&template, 4.0);
        let mut out = template.fit_onto(&samples, |p| self.displacement(p));
        out.clamp_to_fold_limit();
        let error = self.max_difference(&out);
        (out, error)
    }

    /// A field on this grid's geometry fitted by least squares to `target` on the tensor sample
    /// grid `samples` (separable: along x for every sample row, then along y per knot column).
    fn fit_onto(&self, samples: &[Vec<f64>; 2], target: impl Fn([f64; 2]) -> [f64; 2]) -> Self {
        let counts = [self.nx(), self.ny()];
        let basis = |points: &[f64], d: usize| -> Vec<Vec<f64>> {
            points
                .iter()
                .map(|x| {
                    (0..counts[d])
                        .map(|j| bspline_basis((x - self.origin_um[d]) / self.spacing_um[d] - j as f64))
                        .collect()
                })
                .collect()
        };
        let [xs, ys] = samples;
        let (bx, by) = (basis(xs, 0), basis(ys, 1));
        let values: Vec<Vec<[f64; 2]>> = ys.iter().map(|&y| xs.iter().map(|&x| target([x, y])).collect()).collect();
        let mut out = self.clone();
        for component in 0..2 {
            let rows: Vec<Vec<f64>> = values
                .iter()
                .map(|row| least_squares(&bx, &row.iter().map(|v| v[component]).collect::<Vec<_>>()))
                .collect();
            for j in 0..counts[0] {
                let column: Vec<f64> = rows.iter().map(|row| row[j]).collect();
                for (i, value) in least_squares(&by, &column).into_iter().enumerate() {
                    out.ctrl_um[component][i][j] = value;
                }
            }
        }
        out
    }

    /// Weighted least-squares rigid motion `A(x) = R x + t` (2D, in the field's axes) of the
    /// displayed mapping `x -> x + D(x)` at the knots. Only interior knots count (the outer ring
    /// is pulled towards zero by the implicit zero knots outside the grid), unless fewer than
    /// three remain. Returns `(R, t)`.
    pub fn rigid_fit(&self) -> ([[f64; 2]; 2], [f64; 2]) {
        let (ny, nx) = (self.ny(), self.nx());
        let interior = ny > 2 && nx > 2 && (ny - 2) * (nx - 2) >= 3;
        let knots: Vec<(usize, usize)> = (0..ny)
            .flat_map(|i| (0..nx).map(move |j| (i, j)))
            .filter(|&(i, j)| !interior || (i > 0 && j > 0 && i + 1 < ny && j + 1 < nx))
            .collect();
        let pairs: Vec<([f64; 2], [f64; 2])> = knots
            .iter()
            .map(|&(i, j)| {
                let x = self.knot_position(i, j);
                let d = self.displacement(x);
                (x, [x[0] + d[0], x[1] + d[1]])
            })
            .collect();
        let n = pairs.len().max(1) as f64;
        let cx = [pairs.iter().map(|p| p.0[0]).sum::<f64>() / n, pairs.iter().map(|p| p.0[1]).sum::<f64>() / n];
        let cy = [pairs.iter().map(|p| p.1[0]).sum::<f64>() / n, pairs.iter().map(|p| p.1[1]).sum::<f64>() / n];
        let (mut sxx, mut sxy, mut syx, mut syy) = (0.0, 0.0, 0.0, 0.0);
        for (x, y) in &pairs {
            let (a, b) = ([x[0] - cx[0], x[1] - cx[1]], [y[0] - cy[0], y[1] - cy[1]]);
            sxx += a[0] * b[0];
            sxy += a[0] * b[1];
            syx += a[1] * b[0];
            syy += a[1] * b[1];
        }
        let angle = (sxy - syx).atan2(sxx + syy);
        let (sin, cos) = angle.sin_cos();
        let rotation = [[cos, -sin], [sin, cos]];
        let t = [
            cy[0] - (rotation[0][0] * cx[0] + rotation[0][1] * cx[1]),
            cy[1] - (rotation[1][0] * cx[0] + rotation[1][1] * cx[1]),
        ];
        (rotation, t)
    }

    /// Move the rigid part of the displayed mapping out of the field: with `A = rigid_fit()` the
    /// layer's placement becomes `P A^-1` (applied by the caller) and the field becomes
    /// `D'(x') = x + D(x) - x'` with `x = A^-1(x')`, fitted onto this grid and fold-clamped.
    /// The mapping is preserved (in the least-squares sense) over `region` (`[[x0, x1], [y0, y1]]`
    /// along the field's axes, normally the image's extent); outside it, it may change.
    /// Returns `(D', R, t, max change)`, the max change being the largest change of the
    /// displayed mapping over `region`.
    pub fn refit_rigid(&self, region: [[f64; 2]; 2]) -> (Self, [[f64; 2]; 2], [f64; 2], f64) {
        let (rotation, t) = self.rigid_fit();
        let inverse = |p: [f64; 2]| {
            let q = [p[0] - t[0], p[1] - t[1]];
            [rotation[0][0] * q[0] + rotation[1][0] * q[1], rotation[0][1] * q[0] + rotation[1][1] * q[1]]
        };
        let target = |p: [f64; 2]| {
            let x = inverse(p);
            let d = self.displacement(x);
            [x[0] + d[0] - p[0], x[1] + d[1] - p[1]]
        };
        let samples: [Vec<f64>; 2] = std::array::from_fn(|d| {
            let step = self.spacing_um[d] / 4.0;
            let count = ((region[d][1] - region[d][0]) / step).ceil().max(1.0) as usize + 1;
            (0..count).map(|k| (region[d][0] + k as f64 * step).min(region[d][1])).collect()
        });
        let mut residual = self.fit_onto(&samples, target);
        residual.clamp_to_fold_limit();
        let mut change = 0.0_f64;
        for &y in &samples[1] {
            for &x in &samples[0] {
                let (fitted, wanted) = (residual.displacement([x, y]), target([x, y]));
                change = change.max((fitted[0] - wanted[0]).hypot(fitted[1] - wanted[1]));
            }
        }
        (residual, rotation, t, change)
    }

    /// Clamp knots one at a time into their fold-safe intervals until no neighbour pair exceeds
    /// the fold limit (a few sweeps; each sweep only moves violating knots).
    pub fn clamp_to_fold_limit(&mut self) {
        for _ in 0..64 {
            let violating: std::collections::BTreeSet<(usize, usize)> = self
                .fold_violations()
                .flat_map(|violation| violation.knots)
                .filter(|&(i, j)| (0..self.ny() as i64).contains(&i) && (0..self.nx() as i64).contains(&j))
                .map(|(i, j)| (i as usize, j as usize))
                .collect();
            if violating.is_empty() {
                return;
            }
            for (i, j) in violating {
                let (value, _) = self.clamp_control_fold_safe(i, j, self.control(i, j));
                self.set_control(i, j, value);
            }
        }
    }

    /// Row-major `(ny, nx)` interleaved `[d_a, d_b]` float32 control values for GPU upload.
    pub fn interleaved_f32(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.ny() * self.nx() * 2);
        for i in 0..self.ny() {
            for j in 0..self.nx() {
                out.push(self.ctrl_um[0][i][j] as f32);
                out.push(self.ctrl_um[1][i][j] as f32);
            }
        }
        out
    }
}

/// Least-squares solution of `basis * x = values` (rows are samples) by the normal equations
/// with Gaussian elimination; the B-spline normal matrix is symmetric positive definite.
fn least_squares(basis: &[Vec<f64>], values: &[f64]) -> Vec<f64> {
    let n = basis.first().map_or(0, Vec::len);
    let mut a = vec![vec![0.0; n + 1]; n];
    for (row, value) in basis.iter().zip(values) {
        for p in 0..n {
            if row[p] == 0.0 {
                continue;
            }
            for q in 0..n {
                a[p][q] += row[p] * row[q];
            }
            a[p][n] += row[p] * value;
        }
    }
    for p in 0..n {
        a[p][p] += 1e-12;
    }
    for col in 0..n {
        let pivot = (col..n).max_by(|&x, &y| a[x][col].abs().total_cmp(&a[y][col].abs())).unwrap_or(col);
        a.swap(col, pivot);
        let diagonal = a[col][col];
        if diagonal.abs() < 1e-300 {
            continue;
        }
        for row in 0..n {
            if row != col {
                let factor = a[row][col] / diagonal;
                if factor != 0.0 {
                    for k in col..=n {
                        a[row][k] -= factor * a[col][k];
                    }
                }
            }
        }
    }
    (0..n).map(|p| if a[p][p].abs() < 1e-300 { 0.0 } else { a[p][n] / a[p][p] }).collect()
}

/// Current displacement of one live image layer. `revision` increases on every accepted edit
/// and is the cache authority for derived renderer resources.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformation {
    pub revision: u64,
    /// `sidecar`, `edited`, `restored` or `api`.
    pub origin: String,
    pub field: BSplineDisplacementV1,
}

/// Replace (or with `None`, remove) one live layer's displacement.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformationEdit {
    pub field: Option<BSplineDisplacementV1>,
    /// Optional free text for the audit file, e.g. `knot drag`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional rigid placement applied in the same commit (a gesture that changes both the
    /// field and the placement is saved atomically; validated like the placement endpoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<crate::ImageInstancePlacementEdit>,
}

/// Export record for pipelines: every image layer with its stable identity and displacement.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformationExport {
    pub layer_id: u64,
    pub instance_id: String,
    pub dataset_id: String,
    pub source_path: String,
    pub name: String,
    pub deformation: Option<LayerDeformation>,
    /// The instance's canonical rigid placement when the record was made (world from the layer's
    /// own physical frame); absent for records written before placements were exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<crate::RigidPlacement>,
}

/// A durable record of the last committed edit of one image instance, independent of the
/// browser view scope that made it.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedLayerDeformation {
    /// Canonical dataset ID of the view's primary (reference) image.
    pub primary_dataset_id: String,
    pub layer: LayerDeformationExport,
    pub saved_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `GET /v1/datasets/{dataset}/deformations`: the caller's live layers and every saved edit for
/// views whose primary image is this dataset.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LayerDeformationsResponse {
    pub live: Vec<LayerDeformationExport>,
    pub saved: Vec<SavedLayerDeformation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> BSplineDisplacementV1 {
        let mut field = BSplineDisplacementV1 {
            kind: BSPLINE_DISPLACEMENT_V1.into(),
            frame: default_frame(),
            axes: default_axes(),
            origin_um: [1000.0, 2000.0],
            spacing_um: [500.0, 400.0],
            shape: [3, 4],
            ctrl_um: vec![vec![vec![0.0; 4]; 3]; 2],
            basis: default_basis(),
            knot_origin_offset: -1,
            extra: Default::default(),
        };
        field.ctrl_um[0][1][2] = 100.0;
        field.ctrl_um[1][1][1] = -60.0;
        field
    }

    #[test]
    fn worked_example_matches_design_note() {
        let field = example();
        field.validate().unwrap();
        // On knot (i=1, j=2): x picks the centre weight squared; y sees the neighbour knot.
        let d = field.displacement([2000.0, 2400.0]);
        assert!((d[0] - 100.0 * (2.0_f64 / 3.0).powi(2)).abs() < 1e-9);
        assert!((d[1] + 60.0 * (1.0 / 6.0) * (2.0 / 3.0)).abs() < 1e-9);
        // Between knots, t = (1.75, 1.25); same value as the numpy reference.
        let d = field.displacement([1875.0, 2500.0]);
        assert!((d[0] - 37.451_850_04).abs() < 1e-6, "{d:?}");
        assert!((d[1] + 11.570_231_12).abs() < 1e-6, "{d:?}");
    }

    #[test]
    fn four_tap_weights_equal_the_centred_basis() {
        for step in 0..200 {
            let t = -3.0 + step as f64 * 0.047;
            let (j0, w) = bspline_weights(t);
            for (k, weight) in w.iter().enumerate() {
                let expected = bspline_basis(t - (j0 + k as i64) as f64);
                assert!((weight - expected).abs() < 1e-12);
            }
            assert!((w.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn json_round_trip_preserves_extensions_and_rejects_bad_shapes() {
        let text = r#"{"type":"bspline_displacement_v1","frame":"layer_physical_um","axes":["x","y"],
          "origin_um":[0,0],"spacing_um":[8000,8000],"shape":[1,2],
          "ctrl_um":[[[1,2]],[[3,4]]],"basis":"uniform_cubic_bspline","knot_origin_offset":-1,
          "provenance":{"fit":"v3"}}"#;
        let field: BSplineDisplacementV1 = serde_json::from_str(text).unwrap();
        field.validate().unwrap();
        assert_eq!(field.extra["provenance"]["fit"], "v3");
        let again: serde_json::Value = serde_json::to_value(&field).unwrap();
        assert_eq!(again["provenance"]["fit"], "v3");
        assert_eq!(again["type"], "bspline_displacement_v1");
        let mut bad = field.clone();
        bad.shape = [2, 2];
        assert!(bad.validate().is_err());
        let mut bad = field;
        bad.spacing_um = [0.0, 1.0];
        assert!(bad.validate().is_err());
    }

    fn pseudo_random(seed: &mut u64) -> f64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }

    fn random_field(seed: &mut u64, amplitude: f64) -> BSplineDisplacementV1 {
        let mut field = example();
        for plane in &mut field.ctrl_um {
            for row in plane {
                row.iter_mut().for_each(|value| *value = amplitude * pseudo_random(seed));
            }
        }
        field
    }

    #[test]
    fn max_jacobian_entry_bounds_the_numerical_jacobian() {
        let mut seed = 7;
        for _ in 0..20 {
            let field = random_field(&mut seed, 150.0);
            let bound = field.max_jacobian_entry();
            let h = 0.01;
            for step in 0..400 {
                // Sample beyond the grid edges too, where the implicit zero knots apply.
                let p = [
                    -500.0 + 3500.0 * (step % 20) as f64 / 19.0,
                    1000.0 + 2400.0 * (step / 20) as f64 / 19.0,
                ];
                for axis in 0..2 {
                    let mut a = p;
                    let mut b = p;
                    a[axis] -= h;
                    b[axis] += h;
                    let (da, db) = (field.displacement(a), field.displacement(b));
                    for component in 0..2 {
                        let derivative = (db[component] - da[component]) / (2.0 * h);
                        assert!(derivative.abs() <= bound * (1.0 + 1e-6) + 1e-9,
                            "{derivative} > {bound}");
                    }
                }
            }
        }
    }

    #[test]
    fn fold_safe_clamp_keeps_every_neighbour_difference_within_the_limit() {
        let mut seed = 11;
        for _ in 0..50 {
            let mut field = random_field(&mut seed, 40.0);
            assert!(!field.exceeds_fold_limit());
            let (i, j) = (1, 2);
            let proposed = [20_000.0 * pseudo_random(&mut seed), 20_000.0 * pseudo_random(&mut seed)];
            let (value, clamped) = field.clamp_control_fold_safe(i, j, proposed);
            assert!(clamped);
            field.set_control(i, j, value);
            assert!(!field.exceeds_fold_limit(), "{:?}", field.fold_violations().next());
            assert!(field.max_jacobian_entry() <= BSPLINE_MAX_JACOBIAN_ENTRY * (1.0 + 1e-9));
            // A value already inside the interval is left alone.
            let small = [value[0] * 0.5 + field.control(1, 1)[0] * 0.5, value[1]];
            let (same, clamped) = field.clamp_control_fold_safe(i, j, small);
            assert_eq!((same, clamped), (small, false));
        }
    }

    #[test]
    fn admit_edit_clamps_one_knot_and_rejects_other_folding_grids() {
        let current = example();
        assert!(!current.exceeds_fold_limit());
        // Within the limit: unchanged.
        let mut small = current.clone();
        small.set_control(1, 2, [90.0, 5.0]);
        assert_eq!(small.clone().admit_edit(Some(&current), None).unwrap(), (small, false));
        // One knot far beyond the limit: that knot is clamped.
        let mut large = current.clone();
        large.set_control(1, 2, [5000.0, -4000.0]);
        let (admitted, clamped) = large.admit_edit(Some(&current), None).unwrap();
        assert!(clamped && !admitted.exceeds_fold_limit());
        assert_eq!(admitted.control(0, 0), current.control(0, 0));
        // Two knots changed into a folding grid: rejected.
        let mut two = current.clone();
        two.set_control(1, 2, [5000.0, 0.0]);
        two.set_control(0, 0, [-5000.0, 0.0]);
        assert!(two.clone().admit_edit(Some(&current), None).is_err());
        // A whole new folding grid without a current one: rejected.
        assert!(two.admit_edit(None, None).is_err());
    }

    #[test]
    fn loaded_fields_beyond_the_limit_are_kept_and_restorable() {
        let mut sidecar = example();
        sidecar.set_control(0, 0, [900.0, 0.0]); // 900 / 500 > 0.25
        assert!(sidecar.exceeds_fold_limit());
        // An edit elsewhere keeps the loaded violation untouched.
        let mut edit = sidecar.clone();
        edit.set_control(2, 3, [10.0, 10.0]);
        let (admitted, clamped) = edit.clone().admit_edit(Some(&sidecar), Some(&sidecar)).unwrap();
        assert!(!clamped);
        assert_eq!(admitted.control(0, 0), [900.0, 0.0]);
        // Editing the violating knot clamps only that knot relative to its neighbours.
        let mut drag = sidecar.clone();
        drag.set_control(0, 0, [2000.0, 0.0]);
        let (admitted, clamped) = drag.admit_edit(Some(&sidecar), Some(&sidecar)).unwrap();
        assert!(clamped);
        assert_eq!(admitted.control(0, 0)[0], admitted.fold_safe_interval(0, 0, 0)[1]);
        assert_eq!(admitted.control(2, 3), sidecar.control(2, 3));
        // Undo back to the loaded values is admitted unchanged.
        let (restored, clamped) = sidecar.clone().admit_edit(Some(&admitted), Some(&sidecar)).unwrap();
        assert!(!clamped);
        assert_eq!(restored, sidecar);
    }

    #[test]
    fn combined_edit_and_export_keep_old_bodies_valid() {
        let old: LayerDeformationEdit =
            serde_json::from_str(r#"{"field": null, "reason": "knot drag"}"#).unwrap();
        assert_eq!(old.placement, None);
        let placement = crate::RigidPlacement::new([0.0, 0.0, 0.2, 0.98], [10.0, -5.0, 0.0]).unwrap();
        let combined = LayerDeformationEdit {
            field: Some(example()),
            reason: Some("rotate layer".into()),
            placement: Some(crate::ImageInstancePlacementEdit {
                placement,
                source_revision: "rev".into(),
                physical_unit: "micrometer".into(),
            }),
        };
        let wire = serde_json::to_value(&combined).unwrap();
        assert_eq!(wire["placement"]["sourceRevision"], "rev");
        assert_eq!(serde_json::from_value::<LayerDeformationEdit>(wire).unwrap(), combined);
        let export: LayerDeformationExport = serde_json::from_str(
            r#"{"layerId": 3, "instanceId": "upper", "datasetId": "d", "sourcePath": "/p", "name": "n", "deformation": null}"#,
        )
        .unwrap();
        assert_eq!(export.placement, None);
    }

    #[test]
    fn refine_is_exact_and_keeps_the_fold_bound() {
        let mut seed = 5;
        for _ in 0..10 {
            let field = random_field(&mut seed, 60.0);
            let fine = field.refined();
            fine.validate().unwrap();
            assert_eq!(fine.shape, [2 * 3 + 3, 2 * 4 + 3]);
            assert!(field.max_difference(&fine) < 1e-9, "{}", field.max_difference(&fine));
            assert!(fine.max_jacobian_entry() <= field.max_jacobian_entry() * (1.0 + 1e-12));
        }
    }

    #[test]
    fn extend_is_exact_and_crop_reports_its_error() {
        let mut seed = 9;
        let field = random_field(&mut seed, 60.0);
        let wide = field.extended(2);
        assert_eq!(wide.shape, [7, 8]);
        assert!(field.max_difference(&wide) < 1e-12);
        let back = wide.cropped(2).unwrap();
        assert_eq!(back, field);
        let small = field.cropped(1).unwrap();
        assert_eq!(small.shape, [1, 2]);
        assert!(field.max_difference(&small) > 1.0);
        assert!(field.cropped(2).is_none());
    }

    #[test]
    fn coarsen_of_a_refined_field_recovers_it() {
        let mut seed = 13;
        let field = random_field(&mut seed, 60.0);
        let (coarse, error) = field.refined().coarsened();
        assert!(error < 1e-6, "{error}");
        assert!(field.max_difference(&coarse) < 1e-6);
        // A field with detail finer than the coarse grid is approximated, and the error says so.
        let (approximate, error) = field.coarsened();
        assert!(error > 1.0, "{error}");
        assert!((field.max_difference(&approximate) - error).abs() < 1e-9);
        assert!(!approximate.exceeds_fold_limit());
    }

    #[test]
    fn grid_changes_of_an_exceeding_grid_are_admitted_when_not_worse() {
        let mut loaded = example();
        loaded.set_control(1, 1, [400.0, 0.0]);
        assert!(loaded.exceeds_fold_limit());
        let fine = loaded.refined();
        assert!(fine.exceeds_fold_limit());
        assert!(fine.admit_edit(Some(&loaded), None).is_ok());
        let mut worse = loaded.extended(1);
        worse.set_control(2, 2, [900.0, 0.0]);
        assert!(worse.admit_edit(Some(&loaded), None).is_err());
    }

    #[test]
    fn refit_rigid_moves_a_rigid_displacement_out_of_the_field() {
        // A field whose interior displays a rigid motion: x + D(x) = R x + t at interior knots.
        let mut field = BSplineDisplacementV1::zero_covering([0, 1], [0.0, 0.0], [20_000.0, 16_000.0], [2_000.0, 2_000.0]);
        let (sin, cos) = 0.03_f64.sin_cos();
        let t = [150.0, -90.0];
        let centre = [10_000.0, 8_000.0];
        for i in 0..field.ny() {
            for j in 0..field.nx() {
                let x = field.knot_position(i, j);
                let q = [x[0] - centre[0], x[1] - centre[1]];
                let moved = [centre[0] + cos * q[0] - sin * q[1] + t[0], centre[1] + sin * q[0] + cos * q[1] + t[1]];
                field.set_control(i, j, [moved[0] - x[0], moved[1] - x[1]]);
            }
        }
        let (rotation, _, ) = field.rigid_fit();
        assert!((rotation[1][0] - sin).abs() < 1e-3, "{rotation:?}");
        // Preserve the mapping over the interior-knot box (the "image" of this test grid).
        let lo = field.knot_position(1, 1);
        let hi = field.knot_position(field.ny() - 2, field.nx() - 2);
        let region = [[lo[0], hi[0]], [lo[1], hi[1]]];
        let (residual, _, _, change) = field.refit_rigid(region);
        // Inside the region the residual is small and the displayed mapping is kept.
        let mut inside = 0.0_f64;
        for k in 0..=20 {
            for l in 0..=20 {
                let p = [lo[0] + (hi[0] - lo[0]) * k as f64 / 20.0, lo[1] + (hi[1] - lo[1]) * l as f64 / 20.0];
                let d = residual.displacement(p);
                inside = inside.max(d[0].hypot(d[1]));
            }
        }
        let [orig_a, orig_b] = field.max_abs_control();
        assert!(inside < 0.05 * orig_a.max(orig_b), "{inside} vs {orig_a} {orig_b}");
        assert!(change < 0.05 * orig_a.max(orig_b), "{change}");
        // A field without a rigid part is left (almost) alone.
        let mut seed = 21;
        let wiggle = random_field(&mut seed, 20.0);
        let support = wiggle.support();
        let (again, _, t_again, change) = wiggle.refit_rigid(support);
        assert!(t_again[0].hypot(t_again[1]) < 50.0 && change < 20.0, "{t_again:?} {change}");
        assert!(!again.exceeds_fold_limit());
    }

    #[test]
    fn outside_grid_is_zero() {
        let field = example();
        assert_eq!(field.displacement([-1.0e6, 2400.0]), [0.0, 0.0]);
        assert_eq!(field.displacement([2000.0, 1.0e6]), [0.0, 0.0]);
    }
}
