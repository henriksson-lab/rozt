//! Backend-neutral plate display vocabulary shared by request identity and presentation state.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlateDisplayMode {
    None,
    Layout,
    Miniatures,
    Detections,
    Tracks,
    Statistics,
    Qc,
}
