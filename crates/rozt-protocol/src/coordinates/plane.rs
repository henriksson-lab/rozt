//! Canonical orthogonal planes and their XYZ axis mappings.

use super::axis::{Axis3, Xyz};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Deserialize,
    Eq,
    Hash,
    JsonSchema,
    Ord,
    PartialEq,
    PartialOrd,
    Serialize,
)]
#[serde(rename_all = "camelCase")]
pub enum OrthogonalPlane {
    #[default]
    Xy,
    Xz,
    Yz,
}

impl OrthogonalPlane {
    pub const fn axes(self) -> (usize, usize, usize) {
        match self {
            Self::Xy => (0, 1, 2),
            Self::Xz => (0, 2, 1),
            Self::Yz => (1, 2, 0),
        }
    }
    pub const fn frame(self) -> PlaneFrame {
        match self {
            Self::Xy => PlaneFrame::new(self, Axis3::X, Axis3::Y, Axis3::Z),
            Self::Xz => PlaneFrame::new(self, Axis3::X, Axis3::Z, Axis3::Y),
            Self::Yz => PlaneFrame::new(self, Axis3::Y, Axis3::Z, Axis3::X),
        }
    }
    pub const fn index(self) -> usize {
        match self {
            Self::Xy => 0,
            Self::Xz => 1,
            Self::Yz => 2,
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Xy => "XY",
            Self::Xz => "XZ",
            Self::Yz => "YZ",
        }
    }
    pub const fn route_token(self) -> &'static str {
        match self {
            Self::Xy => "xy",
            Self::Xz => "xz",
            Self::Yz => "yz",
        }
    }
    pub const fn from_route_token(value: &str) -> Option<Self> {
        match value.as_bytes() {
            b"xy" => Some(Self::Xy),
            b"xz" => Some(Self::Xz),
            b"yz" => Some(Self::Yz),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaneFrame {
    pub plane: OrthogonalPlane,
    pub horizontal: Axis3,
    pub vertical: Axis3,
    pub cut: Axis3,
}

impl PlaneFrame {
    const fn new(plane: OrthogonalPlane, horizontal: Axis3, vertical: Axis3, cut: Axis3) -> Self {
        Self {
            plane,
            horizontal,
            vertical,
            cut,
        }
    }
    pub const fn axis_indices(self) -> (usize, usize, usize) {
        (
            self.horizontal.index(),
            self.vertical.index(),
            self.cut.index(),
        )
    }
    pub fn plane_to_xyz<T: Copy>(self, uv: [T; 2], cut: T) -> [T; 3] {
        self.plane_to_xyz_typed(uv, cut).into_array()
    }
    pub fn plane_to_xyz_typed<T: Copy>(self, uv: [T; 2], cut: T) -> Xyz<T> {
        let mut xyz = Xyz([cut; 3]);
        xyz[self.horizontal] = uv[0];
        xyz[self.vertical] = uv[1];
        xyz
    }
    pub fn xyz_to_plane<T: Copy>(self, xyz: [T; 3]) -> ([T; 2], T) {
        self.xyz_to_plane_typed(Xyz(xyz))
    }
    pub fn xyz_to_plane_typed<T: Copy>(self, xyz: Xyz<T>) -> ([T; 2], T) {
        ([xyz[self.horizontal], xyz[self.vertical]], xyz[self.cut])
    }
    pub fn plane_values<T: Copy>(self, xyz: [T; 3]) -> [T; 2] {
        [xyz[self.horizontal.index()], xyz[self.vertical.index()]]
    }
}

pub type SamPlane = OrthogonalPlane;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PerPlane<T> {
    pub xy: T,
    pub xz: T,
    pub yz: T,
}

impl<T> PerPlane<T> {
    pub fn get(&self, plane: OrthogonalPlane) -> &T {
        match plane {
            OrthogonalPlane::Xy => &self.xy,
            OrthogonalPlane::Xz => &self.xz,
            OrthogonalPlane::Yz => &self.yz,
        }
    }
    pub fn get_mut(&mut self, plane: OrthogonalPlane) -> &mut T {
        match plane {
            OrthogonalPlane::Xy => &mut self.xy,
            OrthogonalPlane::Xz => &mut self.xz,
            OrthogonalPlane::Yz => &mut self.yz,
        }
    }
    pub fn from_fn(mut value: impl FnMut(OrthogonalPlane) -> T) -> Self {
        Self {
            xy: value(OrthogonalPlane::Xy),
            xz: value(OrthogonalPlane::Xz),
            yz: value(OrthogonalPlane::Yz),
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = (OrthogonalPlane, &T)> {
        [
            (OrthogonalPlane::Xy, &self.xy),
            (OrthogonalPlane::Xz, &self.xz),
            (OrthogonalPlane::Yz, &self.yz),
        ]
        .into_iter()
    }
}
