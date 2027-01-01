use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A canonical spatial axis. Array indices throughout ROZT remain XYZ ordered.
#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "camelCase")]
pub enum Axis3 {
    X,
    Y,
    Z,
}

/// A three-vector whose storage order is explicitly X, Y, Z.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Xyz<T>(pub [T; 3]);

/// A three-vector whose storage order is explicitly Z, Y, X, as used by array/storage APIs.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct Zyx<T>(pub [T; 3]);

impl Axis3 {
    pub const fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

impl<T> Xyz<T> {
    pub const fn new(x: T, y: T, z: T) -> Self {
        Self([x, y, z])
    }

    pub fn from_fn(mut value: impl FnMut(Axis3) -> T) -> Self {
        Self([value(Axis3::X), value(Axis3::Y), value(Axis3::Z)])
    }

    pub fn into_array(self) -> [T; 3] {
        self.0
    }
}

impl<T> Zyx<T> {
    pub const fn new(z: T, y: T, x: T) -> Self {
        Self([z, y, x])
    }

    pub fn into_array(self) -> [T; 3] {
        self.0
    }
}

impl<T> From<[T; 3]> for Xyz<T> {
    fn from(value: [T; 3]) -> Self {
        Self(value)
    }
}
impl<T> From<Xyz<T>> for [T; 3] {
    fn from(value: Xyz<T>) -> Self {
        value.0
    }
}
impl<T> From<[T; 3]> for Zyx<T> {
    fn from(value: [T; 3]) -> Self {
        Self(value)
    }
}
impl<T> From<Zyx<T>> for [T; 3] {
    fn from(value: Zyx<T>) -> Self {
        value.0
    }
}

impl<T> std::ops::Index<Axis3> for Xyz<T> {
    type Output = T;
    fn index(&self, axis: Axis3) -> &Self::Output {
        &self.0[axis.index()]
    }
}
impl<T> std::ops::IndexMut<Axis3> for Xyz<T> {
    fn index_mut(&mut self, axis: Axis3) -> &mut Self::Output {
        &mut self.0[axis.index()]
    }
}
impl<T> std::ops::Index<Axis3> for Zyx<T> {
    type Output = T;
    fn index(&self, axis: Axis3) -> &Self::Output {
        &self.0[2 - axis.index()]
    }
}
impl<T> std::ops::IndexMut<Axis3> for Zyx<T> {
    fn index_mut(&mut self, axis: Axis3) -> &mut Self::Output {
        &mut self.0[2 - axis.index()]
    }
}

impl<T> From<Xyz<T>> for Zyx<T> {
    fn from(value: Xyz<T>) -> Self {
        let [x, y, z] = value.0;
        Self([z, y, x])
    }
}
impl<T> From<Zyx<T>> for Xyz<T> {
    fn from(value: Zyx<T>) -> Self {
        let [z, y, x] = value.0;
        Self([x, y, z])
    }
}
