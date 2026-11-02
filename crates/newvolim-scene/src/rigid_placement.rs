//! Canonical rigid placement in the scene's physical coordinate system.
//!
//! The protocol crate has a distinct wire DTO with the same serialized shape.  Keeping the
//! identities separate prevents scientific code from depending on a transport representation;
//! conversion at the boundary is explicit and tested.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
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
        struct Value {
            #[serde(default = "identity_quaternion")]
            rotation_xyzw: [f64; 4],
            #[serde(default)]
            translation_xyz: [f64; 3],
        }

        let value = Value::deserialize(deserializer)?;
        Self::new(value.rotation_xyzw, value.translation_xyz).map_err(serde::de::Error::custom)
    }
}

const fn identity_quaternion() -> [f64; 4] {
    [0., 0., 0., 1.]
}

impl Default for RigidPlacement {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl RigidPlacement {
    pub const IDENTITY: Self = Self {
        rotation_xyzw: identity_quaternion(),
        translation_xyz: [0.; 3],
    };

    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    /// Validate and canonicalize a physical placement.
    pub fn new(rotation_xyzw: [f64; 4], translation_xyz: [f64; 3]) -> Result<Self, String> {
        if rotation_xyzw
            .iter()
            .chain(translation_xyz.iter())
            .any(|value| !value.is_finite())
        {
            return Err("rigid placement requires finite rotation and translation".into());
        }
        let largest = rotation_xyzw
            .iter()
            .map(|value| value.abs())
            .fold(0., f64::max);
        if largest == 0. {
            return Err("rigid placement quaternion must be nonzero".into());
        }
        let mut quaternion = rotation_xyzw.map(|value| value / largest);
        let norm = quaternion
            .iter()
            .map(|value| value * value)
            .sum::<f64>()
            .sqrt();
        quaternion = if (largest * norm - 1.).abs() <= 8. * f64::EPSILON {
            rotation_xyzw
        } else {
            quaternion.map(|value| value / norm)
        };
        let sign = if quaternion[3] != 0. {
            quaternion[3]
        } else {
            *quaternion.iter().find(|&&value| value != 0.).unwrap()
        };
        if sign < 0. {
            quaternion = quaternion.map(|value| -value);
        }
        quaternion = quaternion.map(|value| if value == 0. { 0. } else { value });
        Ok(Self {
            rotation_xyzw: quaternion,
            translation_xyz,
        })
    }

    pub fn validated(self) -> Result<Self, String> {
        Self::new(self.rotation_xyzw, self.translation_xyz)
    }

    pub fn rotate(self, vector: [f64; 3]) -> [f64; 3] {
        let q = self.rotation_xyzw;
        let axis = [q[0], q[1], q[2]];
        let axis_cross_vector = cross(axis, vector);
        let cross_cross = cross(axis, axis_cross_vector);
        std::array::from_fn(|index| {
            vector[index] + 2. * (q[3] * axis_cross_vector[index] + cross_cross[index])
        })
    }

    pub fn inverse_rotate(self, vector: [f64; 3]) -> [f64; 3] {
        Self {
            rotation_xyzw: [
                -self.rotation_xyzw[0],
                -self.rotation_xyzw[1],
                -self.rotation_xyzw[2],
                self.rotation_xyzw[3],
            ],
            translation_xyz: [0.; 3],
        }
        .rotate(vector)
    }

    pub fn transform_point(self, point: [f64; 3]) -> [f64; 3] {
        add(self.rotate(point), self.translation_xyz)
    }

    pub fn inverse_point(self, point: [f64; 3]) -> [f64; 3] {
        self.inverse_rotate(subtract(point, self.translation_xyz))
    }

    /// Compose as `after(self(point))`.
    pub fn then(self, after: Self) -> Result<Self, String> {
        Self::new(
            quaternion_product(after.rotation_xyzw, self.rotation_xyzw),
            after.transform_point(self.translation_xyz),
        )
    }

    pub fn inverse(self) -> Result<Self, String> {
        let q = self.rotation_xyzw;
        Self::new(
            [-q[0], -q[1], -q[2], q[3]],
            self.inverse_rotate(self.translation_xyz).map(|value| -value),
        )
    }

    pub fn rotate_about(
        self,
        delta_xyzw: [f64; 4],
        pivot: [f64; 3],
    ) -> Result<Self, String> {
        if pivot.iter().any(|value| !value.is_finite()) {
            return Err("rotation pivot must be finite".into());
        }
        let delta = Self::new(delta_xyzw, [0.; 3])?;
        self.then(Self {
            translation_xyz: subtract(pivot, delta.rotate(pivot)),
            ..delta
        })
    }

    pub fn rotation_matrix(self) -> [[f64; 3]; 3] {
        let columns = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].map(|v| self.rotate(v));
        std::array::from_fn(|row| std::array::from_fn(|column| columns[column][row]))
    }
}

impl From<newvolim_protocol::RigidPlacement> for RigidPlacement {
    fn from(value: newvolim_protocol::RigidPlacement) -> Self {
        // Protocol deserialization has already validated and canonicalized this value.
        Self {
            rotation_xyzw: value.rotation_xyzw,
            translation_xyz: value.translation_xyz,
        }
    }
}

impl From<RigidPlacement> for newvolim_protocol::RigidPlacement {
    fn from(value: RigidPlacement) -> Self {
        // Scene construction has already validated and canonicalized this value.
        Self {
            rotation_xyzw: value.rotation_xyzw,
            translation_xyz: value.translation_xyz,
        }
    }
}

fn add(left: [f64; 3], right: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|index| left[index] + right[index])
}

fn subtract(left: [f64; 3], right: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|index| left[index] - right[index])
}

fn cross(left: [f64; 3], right: [f64; 3]) -> [f64; 3] {
    [
        left[1] * right[2] - left[2] * right[1],
        left[2] * right[0] - left[0] * right[2],
        left[0] * right[1] - left[1] * right[0],
    ]
}

fn quaternion_product(left: [f64; 4], right: [f64; 4]) -> [f64; 4] {
    let vectors_cross = cross([left[0], left[1], left[2]], [right[0], right[1], right[2]]);
    [
        left[3] * right[0] + right[3] * left[0] + vectors_cross[0],
        left[3] * right[1] + right[3] * left[1] + vectors_cross[1],
        left[3] * right[2] + right[3] * left[2] + vectors_cross[2],
        left[3] * right[3] - left[0] * right[0] - left[1] * right[1] - left[2] * right[2],
    ]
}

#[cfg(test)]
mod tests {
    use super::RigidPlacement;

    #[test]
    fn protocol_wire_fixture_round_trips_without_sharing_a_rust_identity() {
        let scene = RigidPlacement::new([0., 0., 2., 2.], [10.5, -20., 3.]).unwrap();
        let wire: newvolim_protocol::RigidPlacement = scene.into();
        let expected = r#"{"rotationXyzw":[0.0,0.0,0.7071067811865475,0.7071067811865475],"translationXyz":[10.5,-20.0,3.0]}"#;
        assert_eq!(serde_json::to_string(&scene).unwrap(), expected);
        assert_eq!(serde_json::to_string(&wire).unwrap(), expected);
        assert_eq!(RigidPlacement::from(wire), scene);
        assert_ne!(
            std::any::TypeId::of::<RigidPlacement>(),
            std::any::TypeId::of::<newvolim_protocol::RigidPlacement>()
        );
    }

    #[test]
    fn canonical_operations_remain_in_the_scene_model() {
        let half = std::f64::consts::FRAC_1_SQRT_2;
        let placement = RigidPlacement::new([0., 0., half, half], [100., -20., 3.]).unwrap();
        let transformed = placement.transform_point([2., 3., 4.]);
        assert_eq!(transformed, [97., -18., 7.]);
        for (actual, expected) in placement
            .inverse_point(transformed)
            .into_iter()
            .zip([2., 3., 4.])
        {
            assert!((actual - expected).abs() < 1e-10);
        }
    }
}
