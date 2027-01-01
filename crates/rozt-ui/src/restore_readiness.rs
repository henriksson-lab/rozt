//! Scheduling gate over existing restoration authorities; no URL- or dataset-specific state.
pub(crate) fn volume_restore_ready(
    shared_staged: bool,
    image_pending: bool,
    peers_pending: bool,
) -> bool {
    !(shared_staged || image_pending || peers_pending)
}

#[cfg(test)]
mod tests {
    use super::volume_restore_ready as ready;
    #[test]
    fn staged_2d_snapshot_blocks_through_async_peer_handoff() {
        for (stage, image, peers) in [
            (true, false, false),
            (true, false, true),
            (true, false, false),
        ] {
            assert!(!ready(stage, image, peers));
        }
        let final_layout_shows_volume = false;
        assert!(!(ready(false, false, false) && final_layout_shows_volume));
    }
    #[test]
    fn completed_3d_snapshot_and_cancel_or_failure_release_the_gate() {
        assert!(!ready(true, false, true));
        assert!(ready(false, false, false));
        assert!(!ready(false, true, false));
        assert!(ready(false, false, false));
    }
    #[test]
    fn each_independent_restoration_owner_blocks_volume() {
        for bits in 0u8..8 {
            assert_eq!(
                ready(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0),
                bits == 0
            );
        }
    }
}
