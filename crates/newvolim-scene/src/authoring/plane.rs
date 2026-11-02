use serde::{Deserialize, Serialize};

/// Which channel, depth and time plane an annotation sits on.
///
/// `c = -1` means "every channel".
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
