//! Proper rigid instance placement in the common scene's physical coordinate unit.
//! Authored voxel calibration remains separate; camera controls do not use this type.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::objects::query::{ObjectOverlayRequest, SelectedLabel3dRequest};

#[derive(Clone, Copy, Debug, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RigidPlacement {
    #[serde(default = "identity_quaternion")]
    pub rotation_xyzw: [f64; 4],
    #[serde(default)]
    pub translation_xyz: [f64; 3],
}
impl<'de> Deserialize<'de> for RigidPlacement {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Wire {
            #[serde(default = "identity_quaternion")]
            rotation_xyzw: [f64; 4],
            #[serde(default)]
            translation_xyz: [f64; 3],
        }
        let wire = Wire::deserialize(deserializer)?;
        Self::new(wire.rotation_xyzw, wire.translation_xyz).map_err(serde::de::Error::custom)
    }
}
/// Source identity of a displayed annotation, separate from its ephemeral scene ID.
#[derive(Clone, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageAnnotationOwner {
    pub instance_id: String,
    pub image_layer_id: u64,
    pub dataset_id: String,
    pub source_revision: String,
    pub annotation_layer_id: u64,
    pub annotation_id: u64,
}

fn identity_quaternion() -> [f64; 4] {
    [0., 0., 0., 1.]
}
impl Default for RigidPlacement {
    fn default() -> Self {
        Self::IDENTITY
    }
}
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] + b[i])
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn product(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let c = cross([a[0], a[1], a[2]], [b[0], b[1], b[2]]);
    [
        a[3] * b[0] + b[3] * a[0] + c[0],
        a[3] * b[1] + b[3] * a[1] + c[1],
        a[3] * b[2] + b[3] * a[2] + c[2],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}
impl RigidPlacement {
    pub const IDENTITY: Self = Self {
        rotation_xyzw: [0., 0., 0., 1.],
        translation_xyz: [0.; 3],
    };
    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }
    /// Validate at a wire/state boundary. Scale normalization avoids norm overflow
    /// and underflow; q and -q have the same canonical representation.
    pub fn new(rotation_xyzw: [f64; 4], translation_xyz: [f64; 3]) -> Result<Self, String> {
        if rotation_xyzw
            .iter()
            .chain(translation_xyz.iter())
            .any(|x| !x.is_finite())
        {
            return Err("rigid placement requires finite rotation and translation".into());
        }
        let largest = rotation_xyzw.iter().map(|v| v.abs()).fold(0., f64::max);
        if largest == 0. {
            return Err("rigid placement quaternion must be nonzero".into());
        }
        let mut q = rotation_xyzw.map(|v| v / largest);
        let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt();
        // Preserve an already unit input to make validation idempotent across
        // saved-view capture/apply. Normalize other finite nonzero inputs.
        q = if (largest * norm - 1.).abs() <= 8. * f64::EPSILON {
            rotation_xyzw
        } else {
            q.map(|v| v / norm)
        };
        let sign = if q[3] != 0. {
            q[3]
        } else {
            *q.iter().find(|&&v| v != 0.).unwrap()
        };
        if sign < 0. {
            q = q.map(|v| -v);
        }
        q = q.map(|v| if v == 0. { 0. } else { v });
        Ok(Self {
            rotation_xyzw: q,
            translation_xyz,
        })
    }
    pub fn validated(self) -> Result<Self, String> {
        Self::new(self.rotation_xyzw, self.translation_xyz)
    }
    pub fn rotate(self, v: [f64; 3]) -> [f64; 3] {
        let q = self.rotation_xyzw;
        let axis = [q[0], q[1], q[2]];
        let c = cross(axis, v);
        let cc = cross(axis, c);
        std::array::from_fn(|i| v[i] + 2. * (q[3] * c[i] + cc[i]))
    }
    pub fn inverse_rotate(self, v: [f64; 3]) -> [f64; 3] {
        Self {
            rotation_xyzw: [
                -self.rotation_xyzw[0],
                -self.rotation_xyzw[1],
                -self.rotation_xyzw[2],
                self.rotation_xyzw[3],
            ],
            translation_xyz: [0.; 3],
        }
        .rotate(v)
    }
    pub fn transform_point(self, p: [f64; 3]) -> [f64; 3] {
        add(self.rotate(p), self.translation_xyz)
    }
    pub fn inverse_point(self, p: [f64; 3]) -> [f64; 3] {
        self.inverse_rotate(sub(p, self.translation_xyz))
    }
    /// Compose as `after(self(point))`, never by adding Euler angles.
    pub fn then(self, after: Self) -> Result<Self, String> {
        Self::new(
            product(after.rotation_xyzw, self.rotation_xyzw),
            after.transform_point(self.translation_xyz),
        )
    }
    pub fn inverse(self) -> Result<Self, String> {
        let q = self.rotation_xyzw;
        Self::new(
            [-q[0], -q[1], -q[2], q[3]],
            self.inverse_rotate(self.translation_xyz).map(|v| -v),
        )
    }
    /// Incremental world-axis rotation about a fixed displayed physical pivot.
    pub fn rotate_about(self, delta_xyzw: [f64; 4], pivot: [f64; 3]) -> Result<Self, String> {
        if pivot.iter().any(|v| !v.is_finite()) {
            return Err("rotation pivot must be finite".into());
        }
        let delta = Self::new(delta_xyzw, [0.; 3])?;
        self.then(Self {
            translation_xyz: sub(pivot, delta.rotate(pivot)),
            ..delta
        })
    }
    pub fn rotation_matrix(self) -> [[f64; 3]; 3] {
        let columns = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].map(|v| self.rotate(v));
        std::array::from_fn(|row| std::array::from_fn(|col| columns[col][row]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn close(a: [f64; 3], b: [f64; 3]) {
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 1e-10, "{a:?} != {b:?}");
        }
    }
    #[test]
    fn pose_json_preserves_exact_values_in_buffered_and_direct_deserializers() {
        let pose = RigidPlacement::new(
            [0.9341048000292542, 0.3569989111500301, 0., 0.],
            [-9297.728747118792, 15734.894186777783, 2353.6062266708054],
        )
        .unwrap();
        #[derive(Debug, Deserialize)]
        #[serde(untagged)]
        enum Message {
            Pose(RigidPlacement),
            Other {
                #[serde(rename = "message")]
                _message: String,
            },
        }
        let json = serde_json::to_string(&pose).unwrap();
        let Message::Pose(buffered) = serde_json::from_str::<Message>(&json).unwrap() else {
            panic!("pose was not recognized")
        };
        assert_eq!(pose, buffered);
        assert_eq!(pose, serde_json::from_str(&json).unwrap());
        assert_eq!(
            pose,
            serde_json::from_value(serde_json::to_value(pose).unwrap()).unwrap()
        );
        assert!(serde_json::from_str::<RigidPlacement>(r#"{"translationXyz":["1",2,3]}"#).is_err());
        assert!(
            serde_json::from_str::<RigidPlacement>(r#"{"translationXyz":[1e999,2,3]}"#).is_err()
        );
    }
    #[test]
    fn rotation_and_inverse_preserve_physical_directions() {
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let p = RigidPlacement::new([0., 0., h, h], [100., -20., 3.]).unwrap();
        close(p.transform_point([2., 3., 4.]), [97., -18., 7.]);
        close(p.inverse_point([97., -18., 7.]), [2., 3., 4.]);
        close(
            p.inverse().unwrap().transform_point([97., -18., 7.]),
            [2., 3., 4.],
        );
        close(p.inverse_rotate(p.rotate([2., -7., 3.])), [2., -7., 3.]);
    }
    #[test]
    fn turnover_candidate_is_a_proper_rotation() {
        let a = (41.8320057215693f64.to_radians()) / 2.;
        let p = RigidPlacement::new(
            [a.cos(), a.sin(), 0., 0.],
            [-9297.728747119, 15734.894186778, 0.],
        )
        .unwrap();
        close(p.rotate([0., 0., 1.]), [0., 0., -1.]);
        let r = p.rotation_matrix();
        close(
            [r[0][0], r[1][0], r[2][0]],
            [0.7451035548753858, 0.6669487930209207, 0.],
        );
        close(
            cross(p.rotate([1., 0., 0.]), p.rotate([0., 1., 0.])),
            p.rotate([0., 0., 1.]),
        );
    }
    #[test]
    fn normalization_handles_extremes_and_rejects_invalid_input() {
        assert!(RigidPlacement::new([0.; 4], [0.; 3]).is_err());
        assert!(RigidPlacement::new([0., 0., 0., 1.], [f64::NAN, 0., 0.]).is_err());
        assert!(RigidPlacement::new([0., f64::INFINITY, 0., 1.], [0.; 3]).is_err());
        for scale in [1e-300, 1e300] {
            assert_eq!(
                RigidPlacement::new([0., 0., 0., -scale], [0.; 3]).unwrap(),
                RigidPlacement::IDENTITY
            );
        }
        assert!(serde_json::from_str::<RigidPlacement>(r#"{"rotationXyzw":[0,0,0,0]}"#).is_err());
        assert_eq!(
            serde_json::from_str::<RigidPlacement>("{}").unwrap(),
            RigidPlacement::IDENTITY
        );
        assert!(serde_json::from_str::<RigidPlacement>(r#"{"rotationXYZ":[0,0,0]}"#).is_err());
    }
    #[test]
    fn incremental_rotation_keeps_the_displayed_pivot_fixed() {
        let a = RigidPlacement::new([0., 0., 0., 1.], [10., 20., 30.]).unwrap();
        let pivot = a.transform_point([2., 3., 4.]);
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let b = a.rotate_about([0., h, 0., h], pivot).unwrap();
        close(b.transform_point([2., 3., 4.]), pivot);
        close(
            a.then(b).unwrap().transform_point([1., 2., 3.]),
            b.transform_point(a.transform_point([1., 2., 3.])),
        );
    }
}

/// An overlay recipe owned by an immutable source and displayed through one image instance.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInstanceOverlays {
    pub instance_id: String,
    pub source_revision: String,
    pub placement: RigidPlacement,
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_overlays"
    )]
    pub objects: Vec<ObjectOverlayRequest>,
    #[serde(
        default,
        deserialize_with = "crate::render::wire::deserialize_scene_overlays"
    )]
    pub labels: Vec<SelectedLabel3dRequest>,
}
