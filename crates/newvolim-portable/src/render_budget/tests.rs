// rust-refactor: test-only
use super::*;

fn level(shape_zyx: [u64; 3], chunk_zyx: [u64; 3]) -> LevelGeometry {
    LevelGeometry {
        shape_xyz: zyx(shape_zyx),
        chunk_xyz: zyx(chunk_zyx),
    }
}

/// The clearmap autofluorescence store: one level, 160×640×640 uint16 shards.
fn clearmap() -> LevelGeometry {
    level([1030, 2387, 1422], [160, 640, 640])
}

#[test]
fn single_level_with_huge_shards_cannot_render_3d_and_says_why() {
    let budget = assess_storage(&[clearmap()], "uint16", 2, 1).unwrap();
    assert_eq!(budget.levels, 1);
    assert!(!budget.pyramid);
    assert_eq!(budget.level0_chunk_zyx, [160, 640, 640]);
    assert_eq!(budget.level0_chunk_bytes, 160 * 640 * 640 * 2);
    assert_eq!(budget.finest_3d_level, None);
    assert!(!budget.overview_3d);
    assert_eq!(budget.suggested_chunk_zyx, [64, 128, 128]);
    let message = budget.three_d_error.as_deref().unwrap();
    assert!(message.starts_with(UNRENDERABLE_3D), "{message}");
    assert!(message.contains("no pyramid (1 level)"), "{message}");
    assert!(message.contains("160×640×640"), "{message}");
    assert!(message.contains("131 MB"), "{message}");
    assert!(message.contains("4 MiB GPU page"), "{message}");
    assert!(message.contains("Rechunk to ≤64×128×128"), "{message}");
    assert!(message.contains("add a pyramid"), "{message}");
    assert!(is_unrenderable(message));
}

#[test]
fn single_level_with_huge_shards_exceeds_the_2d_view_budget() {
    let budget = assess_storage(&[clearmap()], "uint16", 2, 1).unwrap();
    // 7 × 4 × 3 chunks: 12 + 21 + 28 plane chunks, 48 distinct.
    assert_eq!(central_planes_chunk_count(clearmap()), 48);
    assert_eq!(budget.fit_view_2d_decode_bytes, 48 * 160 * 640 * 640 * 2);
    let message = budget.two_d_error.as_deref().unwrap();
    assert!(message.starts_with(UNRENDERABLE_2D), "{message}");
    assert!(message.contains("48 chunks"), "{message}");
    assert!(message.contains("6.3 GB"), "{message}");
    assert!(message.contains("2 GiB"), "{message}");
}

#[test]
fn pyramid_with_huge_chunks_everywhere_suggests_rechunking_only() {
    // Four 2× levels with the same oversized chunk: the coarsest level fits the pages whole
    // once rechunked, so only the chunking is wrong.
    let levels = [
        level([512, 2048, 2048], [256, 1024, 1024]),
        level([256, 1024, 1024], [256, 1024, 1024]),
        level([128, 512, 512], [256, 1024, 1024]),
        level([64, 256, 256], [256, 1024, 1024]),
    ];
    let budget = assess_storage(&levels, "uint8", 1, 1).unwrap();
    assert!(budget.pyramid);
    assert_eq!(budget.finest_3d_level, None);
    let message = budget.three_d_error.unwrap();
    assert!(message.contains("has a pyramid (4 levels)"), "{message}");
    assert!(message.contains("Rechunk to ≤"), "{message}");
    assert!(!message.contains("pyramid level"), "{message}");
    assert!(!message.contains("add a pyramid"), "{message}");
}

#[test]
fn a_coarse_level_with_page_sized_chunks_is_renderable() {
    let levels = [
        level([1024, 4096, 4096], [128, 1024, 1024]),
        level([512, 2048, 2048], [128, 1024, 1024]),
        level([64, 128, 128], [64, 128, 128]),
    ];
    let budget = assess_storage(&levels, "uint16", 2, 2).unwrap();
    assert_eq!(budget.finest_3d_level, Some(2));
    assert!(budget.overview_3d);
    assert!(budget.three_d_error.is_none());
    assert!(budget.three_d_warning.is_none());
    assert!(budget.two_d_error.is_none());
}

#[test]
fn small_chunks_without_pyramid_render_but_have_no_overview() {
    let budget =
        assess_storage(&[level([512, 2048, 2048], [64, 128, 128])], "uint16", 2, 1).unwrap();
    assert_eq!(budget.finest_3d_level, Some(0));
    assert!(!budget.overview_3d);
    assert!(budget.three_d_error.is_none());
    assert!(budget.three_d_warning.is_some());
    // A fitted 2D view at level 0 crosses 16×16 + 2×(16×8) − … chunks of 2 MB: under 2 GiB.
    assert!(budget.two_d_error.is_none(), "{:?}", budget.two_d_error);
}

#[test]
fn a_chunk_larger_than_the_array_counts_only_the_array() {
    let small = level([10, 100, 100], [64, 1024, 1024]);
    assert_eq!(small.chunk_voxels(), 100_000);
    assert_eq!(small.whole_level_pages(), Some(1));
    let budget = assess_storage(&[small], "uint16", 2, 1).unwrap();
    assert_eq!(budget.finest_3d_level, Some(0));
    assert!(budget.overview_3d);
}

#[test]
fn whole_level_pages_pack_like_the_portable_planner() {
    // 512 Ki-voxel chunks: two per page, eight chunks on four pages.
    let level = level([128, 128, 256], [64, 64, 128]);
    assert_eq!(level.chunk_voxels(), GPU_PAGE_VOXELS / 2);
    assert_eq!(level.whole_level_pages(), Some(4));
    let one_too_many = LevelGeometry {
        shape_xyz: [512, 128, 129],
        chunk_xyz: [128, 64, 64],
    };
    assert!(one_too_many.whole_level_pages().unwrap() > GPU_PAGE_COUNT);
}

#[test]
fn overview_budget_counts_every_enabled_channel() {
    let coarse = level([123, 256, 256], [32, 64, 64]);
    assert!(coarse.whole_level_pages().unwrap() > GPU_PAGE_COUNT);
    let smaller = level([62, 128, 128], [32, 64, 64]);
    assert_eq!(smaller.whole_level_pages_for_channels(4), Some(4));
    let budget = assess_storage(&[coarse], "uint16", 2, 4).unwrap();
    assert!(!budget.overview_3d);
    assert!(budget.three_d_warning.is_some());
}

#[test]
fn suggested_chunk_fits_a_page_and_keeps_singleton_axes() {
    assert_eq!(suggested_chunk_xyz(clearmap()), [128, 128, 64]);
    let planar = level([1, 40_000, 40_000], [1, 4096, 4096]);
    let suggested = suggested_chunk_xyz(planar);
    assert_eq!(suggested[2], 1);
    assert!(product(suggested) <= GPU_PAGE_VOXELS);
    let fine = level([100, 1000, 1000], [32, 128, 128]);
    assert_eq!(suggested_chunk_xyz(fine), [128, 128, 32]);
}

#[test]
fn human_sizes_read_like_file_sizes() {
    assert_eq!(human_bytes(131_072_000), "131 MB");
    assert_eq!(human_bytes(6_291_456_000), "6.3 GB");
    assert_eq!(human_bytes_binary(GPU_PAGE_BYTES), "4 MiB");
    assert_eq!(
        human_bytes_binary(MAX_ORTHOGONAL_VIEW_DECODE_BYTES),
        "2 GiB"
    );
}
