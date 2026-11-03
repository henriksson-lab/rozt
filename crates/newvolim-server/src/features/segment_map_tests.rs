// Integration coverage belongs beside the feature composition root: the production
// segment-map owner must not depend back on `FeatureStore`, even under `cfg(test)`.
use super::{
    discovery::hashed_color,
    store::{
        labels::segment_map::{fixture, split_fixture},
        FeatureStore,
    },
};
use newvolim_protocol::{
    OrthogonalPlane, SegmentDetachRequest, SegmentMergeRequest, SegmentSeedRef as SeedRef,
    SegmentSplitRequest, SegmentUndoRequest,
};
use ngff_label_map::store;
use std::path::Path;

fn split(a: Vec<SeedRef>, b: Vec<SeedRef>, expected_revision: u64) -> SegmentSplitRequest {
    SegmentSplitRequest {
        expected_revision,
        segment: None,
        seeds_a: a,
        seeds_b: b,
        t: 0,
    }
}

#[test]
fn split_cuts_the_strong_membrane_and_redo_reapplies_it() {
    let root = split_fixture();
    let store = FeatureStore::default();
    let status = store
        .segment_maps()
        .segment_map_status(root.path(), "frag")
        .unwrap();
    assert!(status.region_graph);
    assert!(store.manifests().read(root.path()).unwrap().labels[0].has_region_graph);
    assert_eq!(
        store
            .segment_maps()
            .segment_info(root.path(), "frag", 10)
            .unwrap()
            .fragment_count,
        5
    );
    // seeds: fragment 1 by id, and the voxel z=0, y=0, x=6 (fragment 4)
    let response = store
        .segment_maps()
        .split_segment(
            root.path(),
            "frag",
            split(
                vec![SeedRef::Fragment(1)],
                vec![SeedRef::Voxel([0, 0, 6])],
                0,
            ),
            None,
        )
        .unwrap();
    assert_eq!(response.segment_a, 10);
    assert_eq!(
        response.segment_b, 11,
        "an id above every fragment and segment"
    );
    // fragment 9 touches only fragment 4, so it follows side B
    assert_eq!((response.fragments_a, response.fragments_b), (2, 3));
    assert_eq!(response.status.revision, 1);
    let at = |x, y| {
        store
            .labels()
            .inspect_label(root.path(), "frag", x, y, 0)
            .unwrap()
            .id
    };
    assert_eq!((at(0, 0), at(3, 0), at(4, 0), at(7, 3)), (10, 10, 11, 11));
    // stale revision is a conflict
    let stale = store
        .segment_maps()
        .split_segment(
            root.path(),
            "frag",
            split(vec![SeedRef::Fragment(1)], vec![SeedRef::Fragment(2)], 0),
            None,
        )
        .unwrap_err();
    assert_eq!(stale.kind(), super::FeatureMutationErrorKind::Conflict);
    assert!(stale.to_string().contains("revision conflict"), "{stale}");
    // seeds in different segments are refused
    let mixed = store
        .segment_maps()
        .split_segment(
            root.path(),
            "frag",
            split(vec![SeedRef::Fragment(1)], vec![SeedRef::Fragment(4)], 1),
            None,
        )
        .unwrap_err();
    assert!(
        mixed.to_string().contains("belongs to segment 11"),
        "{mixed}"
    );
    let undone = store
        .segment_maps()
        .undo_segment_map(
            root.path(),
            "frag",
            SegmentUndoRequest {
                expected_revision: 1,
            },
            None,
        )
        .unwrap();
    assert!(undone.status.can_redo);
    assert_eq!(at(4, 0), 10);
    let redone = store
        .segment_maps()
        .redo_segment_map(
            root.path(),
            "frag",
            SegmentUndoRequest {
                expected_revision: 2,
            },
            None,
        )
        .unwrap();
    assert_eq!(redone.edit.redoes, Some(2));
    assert!(!redone.status.can_redo);
    assert_eq!(at(4, 0), 11);
}

#[test]
fn detach_moves_one_fragment_to_a_new_segment() {
    let root = split_fixture();
    let store = FeatureStore::default();
    let response = store
        .segment_maps()
        .detach_fragment(
            root.path(),
            "frag",
            SegmentDetachRequest {
                expected_revision: 0,
                fragment: None,
                point: Some([0, 1, 2]),
                t: 0,
            },
            None,
        )
        .unwrap();
    assert_eq!(response.edit.segments, vec![11]);
    let at = |x, y| {
        store
            .labels()
            .inspect_label(root.path(), "frag", x, y, 0)
            .unwrap()
            .id
    };
    assert_eq!((at(1, 1), at(2, 1), at(4, 1)), (10, 11, 10));
    let info = store
        .segment_maps()
        .segment_info(root.path(), "frag", 11)
        .unwrap();
    assert_eq!((info.fragment_count, info.fragments), (1, vec![2]));
    // a lone fragment cannot be detached from itself
    let alone = store
        .segment_maps()
        .detach_fragment(
            root.path(),
            "frag",
            SegmentDetachRequest {
                expected_revision: 1,
                fragment: Some(2),
                point: None,
                t: 0,
            },
            None,
        )
        .unwrap_err();
    assert!(alone.to_string().contains("only fragment"), "{alone}");
}

#[test]
fn fragment_outlines_are_drawn_inside_a_segment_on_request() {
    let root = split_fixture();
    let store = FeatureStore::default();
    let plain = rgba_with(&store, root.path(), true, false, 8, 4);
    let fragments = rgba_with(&store, root.path(), true, true, 8, 4);
    // Both sides of the fragment 1 | 2 seam are drawn for a clear two-pixel boundary.
    assert_eq!(plain[8 + 2][3], 0);
    assert_ne!(fragments[8 + 2][3], 0);
    assert_ne!(fragments[8 + 3][3], 0);
    assert_ne!(fragments[8 + 2], fragments[8 + 3]);
    // without a split request nothing else changed: segment outlines are the same pixels
    assert_eq!(plain[0][3] != 0, fragments[0][3] != 0);

    // Filled mode also makes fragment interiors visibly distinct without changing the
    // segment's base hue into unrelated per-fragment colours.
    let filled = rgba_with(&store, root.path(), false, true, 8, 4);
    assert_ne!(filled[0], filled[5]);
}

fn rgba(store: &FeatureStore, root: &Path, outline: bool) -> Vec<[u8; 4]> {
    rgba_with(store, root, outline, false, 6, 4)
}

fn rgba_with(
    store: &FeatureStore,
    root: &Path,
    outline: bool,
    fragments: bool,
    width: u32,
    height: u32,
) -> Vec<[u8; 4]> {
    let frame = store
        .labels()
        .label_plane_rgba_at(
            root,
            "frag",
            OrthogonalPlane::Xy,
            0,
            0,
            0,
            0,
            512,
            outline,
            fragments,
            None,
            None,
            1.0,
            0,
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!((frame.width(), frame.height()), (width, height));
    frame.pixels().as_chunks::<4>().0.to_vec()
}

fn at(pixels: &[[u8; 4]], x: usize, y: usize) -> [u8; 4] {
    pixels[y * 6 + x]
}

#[test]
fn tiles_colour_and_outline_segments_not_fragments() {
    let root = fixture(true);
    let store = FeatureStore::default();
    let filled = rgba(&store, root.path(), false);
    let colour = |id| hashed_color(id);
    assert_eq!(at(&filled, 0, 0), colour(10));
    assert_eq!(
        at(&filled, 5, 0),
        colour(10),
        "fragment 2 is drawn as segment 10"
    );
    assert_eq!(at(&filled, 0, 3), colour(20));
    assert_eq!(at(&filled, 5, 3), colour(30));
    // (2, 1) and (3, 1) sit on the fragment 1 | 2 seam inside segment 10: no outline.
    let outline = rgba(&store, root.path(), true);
    assert_eq!(at(&outline, 2, 1)[3], 0);
    assert_eq!(at(&outline, 3, 1)[3], 0);
    assert_ne!(
        at(&outline, 2, 2)[3],
        0,
        "segment 10 meets segment 20 below"
    );
    // Without a map the same seam is an outline between ids 1 and 2.
    let plain = fixture(false);
    let outline = rgba(&store, plain.path(), true);
    assert_ne!(at(&outline, 2, 1)[3], 0);
    assert_eq!(at(&rgba(&store, plain.path(), false), 5, 0), colour(2));
}

#[test]
fn inspection_reports_fragment_and_segment() {
    let root = fixture(true);
    let store = FeatureStore::default();
    let picked = store
        .labels()
        .inspect_label(root.path(), "frag", 4, 1, 0)
        .unwrap();
    assert_eq!(
        (picked.id, picked.fragment, picked.segment_map_revision),
        (10, Some(2), Some(0))
    );
    let plain = fixture(false);
    let picked = store
        .labels()
        .inspect_label(plain.path(), "frag", 4, 1, 0)
        .unwrap();
    assert_eq!((picked.id, picked.fragment), (2, None));
    let manifest = store.manifests().read(root.path()).unwrap();
    assert!(manifest.labels[0].has_segment_map);
}

#[test]
fn merge_conflict_and_undo_in_the_dataset_redraw_tiles() {
    let root = fixture(true);
    let store = FeatureStore::default();
    let status = store
        .segment_maps()
        .segment_map_status(root.path(), "frag")
        .unwrap();
    assert_eq!(
        (status.present, status.revision, status.storage.as_str()),
        (true, 0, "dataset")
    );
    let before = rgba(&store, root.path(), true);
    let merged = store
        .segment_maps()
        .merge_segments(
            root.path(),
            "frag",
            SegmentMergeRequest {
                expected_revision: 0,
                a: 20,
                b: 30,
            },
            Some("tester".into()),
        )
        .unwrap();
    assert_eq!(merged.status.revision, 1);
    assert_eq!(merged.edit.moved_fragments, 1);
    let survivor = merged.edit.segments[0];
    let after = rgba(&store, root.path(), false);
    assert_eq!(at(&after, 0, 3), at(&after, 5, 3));
    assert_eq!(at(&after, 0, 3), hashed_color(survivor));
    assert_ne!(
        rgba(&store, root.path(), true),
        before,
        "the 20 | 30 outline is gone"
    );
    // A second client still at revision 0 is refused.
    let stale = store
        .segment_maps()
        .merge_segments(
            root.path(),
            "frag",
            SegmentMergeRequest {
                expected_revision: 0,
                a: 10,
                b: survivor,
            },
            None,
        )
        .unwrap_err();
    assert_eq!(stale.kind(), super::FeatureMutationErrorKind::Conflict);
    assert!(stale.to_string().contains("revision conflict"), "{stale}");
    let undone = store
        .segment_maps()
        .undo_segment_map(
            root.path(),
            "frag",
            SegmentUndoRequest {
                expected_revision: 1,
            },
            None,
        )
        .unwrap();
    assert_eq!(undone.status.revision, 2);
    assert!(!undone.status.can_undo);
    assert_eq!(rgba(&store, root.path(), true), before);
    // The edit is in the dataset's log, readable by a fresh process.
    let log =
        std::fs::read_to_string(root.path().join("labels/frag/segment-map/edits.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("\"author\":\"tester\""));
    let fresh = FeatureStore::default();
    assert_eq!(
        fresh
            .segment_maps()
            .segment_map_status(root.path(), "frag")
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn a_state_root_keeps_edits_out_of_the_dataset() {
    let root = fixture(true);
    let state = tempfile::tempdir().unwrap();
    let store = FeatureStore::with_state_root(Some(state.path().to_owned()));
    assert_eq!(
        store
            .segment_maps()
            .segment_map_status(root.path(), "frag")
            .unwrap()
            .storage,
        "dataset"
    );
    store
        .segment_maps()
        .merge_segments(
            root.path(),
            "frag",
            SegmentMergeRequest {
                expected_revision: 0,
                a: 10,
                b: 20,
            },
            None,
        )
        .unwrap();
    let status = store
        .segment_maps()
        .segment_map_status(root.path(), "frag")
        .unwrap();
    assert_eq!((status.revision, status.storage.as_str()), (1, "state"));
    let dataset_log =
        std::fs::read(root.path().join("labels/frag/segment-map/edits.jsonl")).unwrap();
    assert!(dataset_log.is_empty(), "the dataset map is untouched");
    let picked = store
        .labels()
        .inspect_label(root.path(), "frag", 0, 3, 0)
        .unwrap();
    assert_eq!(
        picked.id, 10,
        "segment 20 merged into the larger segment 10"
    );
    // A server without the state root still sees the dataset's original map.
    let plain = FeatureStore::default();
    assert_eq!(
        plain
            .labels()
            .inspect_label(root.path(), "frag", 0, 3, 0)
            .unwrap()
            .id,
        20
    );
}

#[test]
fn the_first_merge_on_a_plain_label_creates_its_map() {
    let root = fixture(false);
    let store = FeatureStore::default();
    let status = store
        .segment_maps()
        .segment_map_status(root.path(), "frag")
        .unwrap();
    assert_eq!((status.present, status.storage.as_str()), (false, "none"));
    store
        .segment_maps()
        .merge_segments(
            root.path(),
            "frag",
            SegmentMergeRequest {
                expected_revision: 0,
                a: 3,
                b: 4,
            },
            None,
        )
        .unwrap();
    assert!(store::discover(&root.path().join("labels/frag"))
        .unwrap()
        .is_some());
    assert!(store.manifests().read(root.path()).unwrap().labels[0].has_segment_map);
    let picked = store
        .labels()
        .inspect_label(root.path(), "frag", 5, 3, 0)
        .unwrap();
    assert_eq!((picked.id, picked.fragment), (3, Some(4)));
    assert!(store
        .segment_maps()
        .merge_segments(
            root.path(),
            "frag",
            SegmentMergeRequest {
                expected_revision: 1,
                a: 0,
                b: 4
            },
            None,
        )
        .unwrap_err()
        .to_string()
        .contains("background"));
}
