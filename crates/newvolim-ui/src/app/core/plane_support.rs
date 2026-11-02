//! Pure dimensional support checks shared by application and presentation layers.

use newvolim_protocol::OrthogonalPlane;

pub(in crate::app) fn label_supports_plane(shape_xyz: [u32; 3], plane: OrthogonalPlane) -> bool {
    shape_xyz[2] > 1 || plane == OrthogonalPlane::Xy
}
