// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

/// Which plane an annotation sits on, as QuPath's `ImagePlane`.
///
/// `c = -1` means "every channel", which is QuPath's default and the same thing
/// OME-XML says by leaving `TheC` out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plane {
    pub c: i32,
    pub z: i32,
    pub t: i32,
}

impl Default for Plane {
    fn default() -> Self {
        Plane { c: -1, z: 0, t: 0 }
    }
}

impl Plane {
    pub fn at(z: i32, t: i32) -> Self {
        Plane { c: -1, z, t }
    }

    pub fn is_default(&self) -> bool {
        *self == Plane::default()
    }
}
