pub(super) struct OwnedSamXySlice {
    pub(super) z: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) origin_xy: [f64; 2],
    pub(super) extent_xy: [f64; 2],
    pub(super) runs: Vec<u32>,
}
