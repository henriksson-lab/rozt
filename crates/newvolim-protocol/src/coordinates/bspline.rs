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

    #[test]
    fn outside_grid_is_zero() {
        let field = example();
        assert_eq!(field.displacement([-1.0e6, 2400.0]), [0.0, 0.0]);
        assert_eq!(field.displacement([2000.0, 1.0e6]), [0.0, 0.0]);
    }
}
