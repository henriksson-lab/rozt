// rust-refactor: test-only
use super::*;
use palace_frame::render_local_zarr_with_camera_attachments;

#[test]
fn portable_scene_fallback_order_is_an_explicit_plan() {
    let order = newvolim_render::RenderExtensions::builtin()
        .renderers()
        .descriptors()
        .iter()
        .filter_map(|descriptor| match descriptor.execution {
            newvolim_render::RendererExecution::PortableDemand => Some(RouteRenderer::Demand),
            newvolim_render::RendererExecution::PortableStatic => Some(RouteRenderer::Palace),
            newvolim_render::RendererExecution::PortableWgpu => Some(RouteRenderer::Native),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            RouteRenderer::Demand,
            RouteRenderer::Palace,
            RouteRenderer::Native
        ]
    );
}

#[test]
fn rgba_model_input_composites_straight_alpha_over_black() {
    assert_eq!(
        rgba_over_black_rgb(&[255, 255, 255, 144, 200, 100, 50, 128, 7, 8, 9, 0]),
        vec![144, 144, 144, 100, 50, 25, 0, 0, 0]
    );
}

#[test]
fn source_chunk_plan_lists_more_than_four_channels_without_relaxing_volume_limit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("six-channel.zarr");
    crate::session::write_placement_test_store(&root, 6, 1, [1.0; 3]);
    // Match a normal many-channel microscopy image: all channels exist, but only one is in
    // the initial display recipe. The source manifest must still enumerate the other five.
    let metadata_path = root.join("zarr.json");
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
    for (index, channel) in metadata["attributes"]["omero"]["channels"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        channel["active"] = serde_json::json!(index == 0);
    }
    std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 32,
        height: 24,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };

    let plan = source_chunk_plan_only(&session, request, &[0]).unwrap();
    assert_eq!(plan.layers.len(), 1);
    assert_eq!(plan.layers[0].channels.len(), 6);
    assert_eq!(
        session.layer_channels()[0]
            .channels
            .iter()
            .filter(|channel| channel.enabled)
            .count(),
        1,
        "building a display-neutral source plan must not mutate renderer state"
    );
    let layer = newvolim_scene::LayerId(plan.layers[0].layer_id);
    for index in 1..4 {
        let channel = session.layer_channels()[0].channels[index].clone();
        let state = ChannelState {
            enabled: true,
            color_srgb: channel.color_srgb,
            window: ChannelWindow::new(channel.window_start, channel.window_end).unwrap(),
            opacity: channel.opacity,
            inverted: channel.inverted,
            volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
            isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
        };
        session.set_channel_state(layer, index, state).unwrap();
    }
    let channel = session.layer_channels()[0].channels[4].clone();
    let fifth = ChannelState {
        enabled: true,
        color_srgb: channel.color_srgb,
        window: ChannelWindow::new(channel.window_start, channel.window_end).unwrap(),
        opacity: channel.opacity,
        inverted: channel.inverted,
        volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
        isosurface_value: ((channel.window_start + channel.window_end) * 0.5) as f32,
    };
    assert!(
        session.set_channel_state(layer, 4, fifth).is_err(),
        "the source manifest must not relax Palace's volume channel limit"
    );
}

#[test]
fn scene_step_fits_long_oblique_rays_without_coarsening_short_views() {
    let short =
        palace_core::gpu::PortableRayInterval::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 100.0)
            .unwrap();
    assert_eq!(demand_scene_step_fitting_rays(0.25, &[short]), 0.25);

    let long =
        palace_core::gpu::PortableRayInterval::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 1_400.0)
            .unwrap();
    let step = demand_scene_step_fitting_rays(0.25, &[long]);
    assert!(step > 0.25);
    assert!(
        (1_400.0_f32 / step).ceil()
            <= palace_core::gpu::PortableTransferFunction::MAX_DVR_SAMPLES_PER_RAY as f32
    );
}

/// The session's chunk cache: the second frame's pages are the first's, word for word, and
/// read nothing from disk; a zoomed-out camera picks the level that fits without trying the
/// ones that cannot, while a zoomed-in camera keeps the camera's level.
#[test]
fn chunk_words_le_bytes_frame_the_chunk_words() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(
        dir.path(),
        [(256, 256, 96), (128, 128, 48)],
        [1, 32, 64, 64],
    );
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let layer_id = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .unwrap()[0]
        .layer
        .layer_id;
    // Includes the half-height last z chunk.
    let chunks = [
        Xyz::from([1, 1, 0]),
        Xyz::from([0, 1, 1]),
        Xyz::from([1, 0, 1]),
    ];
    let words = layer_chunk_words(&session, layer_id.0, 1, 0, &chunks).unwrap();
    assert!(words
        .iter()
        .any(|chunk| chunk.iter().any(|&word| word != 0)));
    let framed = words
        .iter()
        .flat_map(|words| {
            std::iter::once(words.len() as u32)
                .chain(words.iter().copied())
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        layer_chunk_words_le_bytes(&session, layer_id.0, 1, 0, &chunks, false).unwrap(),
        framed
    );
    // Compact records change only uniform chunks; expanding them restores the same words.
    let compact = layer_chunk_words_le_bytes(&session, layer_id.0, 1, 0, &chunks, true).unwrap();
    let words_of = |bytes: &[u8]| {
        bytes
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect::<Vec<_>>()
    };
    let compact = words_of(&compact);
    let mut expanded = Vec::new();
    let mut at = 0;
    while at < compact.len() {
        if compact[at] == newvolim_protocol::UNIFORM_CHUNK_MARKER {
            expanded.push(compact[at + 1]);
            expanded.extend(std::iter::repeat_n(compact[at + 2], compact[at + 1] as usize));
            at += 3;
        } else {
            let count = compact[at] as usize;
            expanded.extend_from_slice(&compact[at..at + 1 + count]);
            at += 1 + count;
        }
    }
    assert_eq!(expanded, words_of(&framed));
}

#[test]
fn chunk_cache_serves_repeat_frames_and_level_choice_skips_levels_that_cannot_fit() {
    let dir = tempfile::tempdir().unwrap();
    // Level 0 is 256×256×96 = 6.3 M words, beyond the four pages (4.2 M); level 1 is
    // 128×128×48 = 0.8 M words in 8 chunks of 64×64×32 (the last z chunk half-height).
    let root = chunked_two_level_store(
        dir.path(),
        [(256, 256, 96), (128, 128, 48)],
        [1, 32, 64, 64],
    );
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let layer_id = session.local_layer_render_requests(limits).unwrap()[0]
        .layer
        .layer_id;
    // Level 1: demand every chunk twice.
    let grid = palace_core::gpu::PortableChunkGrid::new([128, 128, 48], [64, 64, 32]).unwrap();
    let tag = palace_core::gpu::PortableResidencyTag::compose(0, 1).unwrap();
    let mut residency =
        palace_core::gpu::PortableResidencyLoop::new(tag, grid, 1, 4_096, 16, 24).unwrap();
    let keys: Vec<_> = (0..8)
        .map(|index| palace_core::gpu::PortableFeedbackKey::new(index, tag).unwrap())
        .collect();
    assert!(matches!(
        residency.absorb(keys).unwrap(),
        palace_core::gpu::PortableResidencyStep::Planned
    ));
    let first = demand_scene_layer_pages(&session, limits, layer_id, 1, &residency, 0, 1).unwrap();
    let (hits, misses, held, words) = session.chunk_cache_stats();
    assert_eq!(
        (hits, misses, held, words),
        (0, 8, 8, 4 * 131072 + 4 * 65536),
        "first frame reads every chunk"
    );
    assert_eq!(session.page_cache_stats().0, 0);
    let second = demand_scene_layer_pages(&session, limits, layer_id, 1, &residency, 0, 1).unwrap();
    assert_eq!(first, second);
    let (hits, misses, _, _) = session.chunk_cache_stats();
    assert_eq!(
        (hits, misses),
        (0, 8),
        "second frame does not revisit the chunk cache"
    );
    assert_eq!(
        session.page_cache_stats().0,
        1,
        "second frame reuses the packed pages"
    );
    // A clone (what the server hands out) shares the cache.
    let clone = session.clone();
    let third = demand_scene_layer_pages(&clone, limits, layer_id, 1, &residency, 0, 1).unwrap();
    assert_eq!(first, third);
    assert_eq!(
        session.chunk_cache_stats().1,
        8,
        "the clone read nothing either"
    );
    assert_eq!(
        session.page_cache_stats().0,
        2,
        "session clones share packed pages"
    );
    session
        .bind_image_layer_identity(layer_id, "rebound-dataset", "revision-2")
        .unwrap();
    assert_eq!(
        session.page_cache_stats().2,
        0,
        "rebinding immutable source identity invalidates packed pages"
    );
    // The chunk route reads through the same cache.
    let words = layer_chunk_words(&session, layer_id.0, 1, 0, &[Xyz::from([1, 1, 0])]).unwrap();
    assert_eq!(
        words[0].as_slice(),
        &first[0].words()[3 * 131072..4 * 131072],
        "chunk 3 is the fourth in page 0"
    );
    assert!(
        layer_chunk_words(&session, layer_id.0, 1, 0, &[Xyz::from([2, 0, 0])]).is_err(),
        "outside the grid"
    );
    let summary = session.layer_channels()[0].channels[0].clone();
    session
        .set_channel_state(
            layer_id,
            0,
            ChannelState {
                enabled: false,
                color_srgb: summary.color_srgb,
                window: ChannelWindow::new(summary.window_start, summary.window_end).unwrap(),
                opacity: summary.opacity,
                inverted: summary.inverted,
                volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                isosurface_value: 0.0,
            },
        )
        .unwrap();
    assert!(session
        .local_layer_render_requests(limits)
        .unwrap()
        .is_empty());
    assert_eq!(
        layer_chunk_words(&session, layer_id.0, 1, 0, &[Xyz::from([1, 1, 0])]).unwrap()[0],
        words[0],
        "immutable source access must not depend on display enablement"
    );
    session
        .set_channel_state(
            layer_id,
            0,
            ChannelState {
                enabled: true,
                color_srgb: summary.color_srgb,
                window: ChannelWindow::new(summary.window_start, summary.window_end).unwrap(),
                opacity: summary.opacity,
                inverted: summary.inverted,
                volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
                isosurface_value: 0.0,
            },
        )
        .unwrap();

    // Level choice: the whole store seen at zoom 1 needs level 1; close to the volume the
    // camera's level 0 stands (a fraction of it may be the working set).
    let size = FrameSize::new(640, 480).unwrap();
    let wide = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [0, 0],
        zoom: 1.0,
    };
    assert_eq!(demand_scene_levels(&session, size, wide).unwrap(), vec![0]);
    assert_eq!(
        demand_scene_levels_fitting(&session, size, wide).unwrap(),
        vec![1]
    );
    let close = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [0, 0],
        zoom: 0.4,
    };
    assert_eq!(
        demand_scene_levels_fitting(&session, size, close).unwrap(),
        vec![0]
    );
    session.open_local_omezarr(&root).unwrap();
    assert_eq!(
        session.chunk_cache_stats(),
        (0, 0, 0, 0),
        "reopening discards decoded chunks"
    );
    assert_eq!(
        session.page_cache_stats(),
        (0, 0, 0, 0),
        "reopening discards packed pages"
    );
    assert_eq!(
        clone.page_cache_stats().0,
        2,
        "an earlier clone keeps its own dataset cache"
    );
}

#[test]
fn repeated_xy_crops_reuse_decoded_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(64, 64, 1), (32, 32, 1)], [1, 1, 32, 32]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let cache = session.dataset_pixels().cache();

    let first = portable_xy_crop_rgba(&session, 0, [0.0, 0.0, 64.0, 64.0], 64).unwrap();
    assert_eq!((first.width, first.height), (64, 64));
    let warmed = cache.stats();
    assert_eq!(
        warmed.source_reads, 4,
        "the first crop warms four source chunks"
    );

    let crop = portable_xy_crop_rgba(&session, 0, [0.0, 0.0, 64.0, 64.0], 64).unwrap();
    let reused = cache.stats();
    assert_eq!((crop.width, crop.height, crop.level), (64, 64, 0));
    assert_eq!(crop.rgba.len(), 64 * 64 * 4);
    assert_eq!(
        reused.source_reads, warmed.source_reads,
        "the second crop must reuse decoded chunks"
    );
    assert!(
        reused.hits_decoded > warmed.hits_decoded,
        "the second crop should register decoded cache hits"
    );
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn full_level_shortcut_matches_feedback_frame_and_rays() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let mut request = NativePortableDrawRequest {
        focus_xyz: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
        orientation: Some([0.0, -0.24740396, 0.0, 0.9689124]),
    };
    for zoom in [1.0, 0.5, 0.25] {
        request.zoom = zoom;
        let levels = demand_scene_levels_fitting(
            &session,
            FrameSize::new(64, 48).unwrap(),
            CameraControls {
                focus_xyz: None,
                orbit_delta: [0, 0],
                zoom,
                orientation: request.orientation,
            },
        )
        .unwrap();
        let shortcut =
            demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &levels)
                .unwrap();
        let feedback = demand_scene_feedback_at_levels(&session, request, &levels).unwrap();
        assert_eq!(shortcut, feedback, "zoom {zoom}");
        let (display, route) = scene_route_frame_for_display(&session, request).unwrap();
        let pick = scene_route_frame(&session, request).unwrap();
        assert_eq!(route, pick.renderer);
        assert_eq!(display, pick.attachments, "zoom {zoom}");
        assert_eq!(pick.rays.len(), 64 * 48);
    }
}

/// Every chunk the scene shader asks for lies inside its channel's grid. A sample point just
/// inside a layer's far face passes the box test, but `floor((p − min) / (max − min) · dims)`
/// in f32 can round up to `dims`, one voxel past the volume — the CPU oracle clamps, the
/// shader did not, and the demand loop then refused the frame ("scene shader demanded a
/// chunk outside its own channel"; the IDR image at pane size was a 500). Checked on the
/// bootstrap pass, which records every chunk the rays cross, over several cameras and the
/// stores at hand; a mirrored public store joins in when present.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn scene_shader_requests_only_chunks_inside_the_grid() {
    let dir = tempfile::tempdir().unwrap();
    let mut roots = vec![
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data/cells3d-anisotropic.ome.zarr"),
        chunked_two_level_store(
            dir.path(),
            [(256, 256, 64), (128, 128, 32)],
            [1, 32, 64, 64],
        ),
    ];
    for mirrored in [
        "/big/henriksson/omezarr-public/6001240.zarr",
        "/big/henriksson/omezarr-public/backpack.ome.zarr",
    ] {
        if PathBuf::from(mirrored).exists() {
            roots.push(PathBuf::from(mirrored));
        }
    }
    let mut checked = 0_usize;
    for root in roots {
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let counts = demand_scene_level_counts(&session).unwrap();
        // The last camera is the page's pane at the orbit that first showed the defect.
        for (orbit, zoom, (width, height)) in [
            ([0, 0], 1.0_f32, (320, 240)),
            ([30, -20], 1.0, (320, 240)),
            ([157, 0], 1.0, (320, 240)),
            ([0, 120], 0.6, (320, 240)),
            ([200, 60], 2.5, (320, 240)),
            ([30, -20], 1.0, (560, 406)),
        ] {
            for level in 0..counts[0] as u32 {
                let request = NativePortableDrawRequest {
                    focus_xyz: None,
                    orientation: None,
                    origin_xyz: [0; 3],
                    extent_xyz: [1; 3],
                    width,
                    height,
                    orbit_x: orbit[0],
                    orbit_y: orbit[1],
                    zoom,
                };
                let scene =
                    prepare_demand_scene(&session, request, &vec![level; counts.len()]).unwrap();
                let (input, table) = assemble_demand_scene(&session, &scene).unwrap();
                let (_, _, requests) = palace_demand_scene_on_adapter(&session, &input, &table)
                    .expect("local adapter");
                for packed in requests.into_iter().filter(|w| *w != u32::MAX) {
                    let key = palace_core::gpu::PortableFeedbackKey::new(
                        packed & 0x00ff_ffff,
                        packed >> 24,
                    )
                    .unwrap();
                    let ordinal =
                        palace_core::gpu::PortableResidencyTag::channel(key.level()) as usize;
                    let (layer_index, _, tag, _) = &scene.loops[ordinal];
                    let grid_counts = scene.layers[*layer_index].grid.counts_xyz();
                    let total = grid_counts[0] * grid_counts[1] * grid_counts[2];
                    assert_eq!(key.level(), *tag, "{}: key for another tag", root.display());
                    assert!(
                        key.chunk_index() < total,
                        "{}: level {level} orbit {orbit:?} zoom {zoom}: chunk {} of {total} ({grid_counts:?})",
                        root.display(),
                        key.chunk_index()
                    );
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 100, "{checked} keys checked");
    eprintln!("checked {checked} recorded keys");
}

/// Where a server frame's time goes on a real store at the page's pane size. Prints, does
/// not assert: a measurement, run by hand.
#[test]
#[ignore = "measurement on the local adapter against the mirrored public stores"]
fn measure_demand_frame_phases() {
    use std::time::Instant;
    for (name, root) in [
        ("idr6001240", "/big/henriksson/omezarr-public/6001240.zarr"),
        (
            "backpack",
            "/big/henriksson/omezarr-public/backpack.ome.zarr",
        ),
    ] {
        let root = PathBuf::from(root);
        if !root.exists() {
            eprintln!("MEASURE {name}: not mirrored, skipped");
            continue;
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let _ = session.portable_device();
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 560,
            height: 406,
            orbit_x: 30,
            orbit_y: -20,
            zoom: 1.0,
        };
        let size = FrameSize::new(560, 406).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [30, -20],
            zoom: 1.0,
        };
        let t = Instant::now();
        let mut levels = demand_scene_levels_fitting(&session, size, controls).unwrap();
        let counts = demand_scene_level_counts(&session).unwrap();
        eprintln!(
            "MEASURE {name}: level choice (budget-aware) {levels:?} of {counts:?} in {:.1} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
        let whole = Instant::now();
        'levels: loop {
            let t = Instant::now();
            let mut scene = prepare_demand_scene(&session, request, &levels).unwrap();
            eprintln!(
                "MEASURE {name}: levels {levels:?}: prepare (camera rays, planning setup) {:.1} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
            for iteration in 0..=DEMAND_SCENE_MAX_ITERATIONS {
                let t = Instant::now();
                let (input, table) = assemble_demand_scene(&session, &scene).unwrap();
                let assemble_ms = t.elapsed().as_secs_f64() * 1e3;
                let planned: usize = scene
                    .loops
                    .iter()
                    .map(|(_, _, _, l)| l.plan().chunks().len())
                    .sum();
                let words: usize = input
                    .to_gpu_input()
                    .map(|g| g.pages.iter().map(Vec::len).sum())
                    .unwrap_or(0);
                let t = Instant::now();
                let (frame, _, requests) =
                    palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
                let dispatch_ms = t.elapsed().as_secs_f64() * 1e3;
                let misses = requests.iter().filter(|w| **w != u32::MAX).count();
                eprintln!(
                    "MEASURE {name}: iteration {iteration}: {planned} chunks resident ({:.1} MiB) — read+assemble {assemble_ms:.1} ms, dispatch+readback {dispatch_ms:.1} ms, {misses} misses",
                    words as f64 * 4.0 / 1048576.0
                );
                let mut per_loop = vec![Vec::new(); scene.loops.len()];
                for packed in requests.into_iter().filter(|w| *w != u32::MAX) {
                    let key = palace_core::gpu::PortableFeedbackKey::new(
                        packed & 0x00ff_ffff,
                        packed >> 24,
                    )
                    .unwrap();
                    per_loop[palace_core::gpu::PortableResidencyTag::channel(key.level()) as usize]
                        .push(key);
                }
                let mut complete = true;
                let mut exceeded = false;
                for ((layer_index, _, tag, residency), keys) in scene.loops.iter_mut().zip(per_loop)
                {
                    let grid = scene.layers[*layer_index].grid;
                    let counts = grid.counts_xyz();
                    let total = counts[0] * counts[1] * counts[2];
                    let bad: Vec<_> = keys
                        .iter()
                        .filter(|k| k.level() != *tag || k.chunk_index() >= total)
                        .map(|k| (k.level(), k.chunk_index()))
                        .collect();
                    if !bad.is_empty() {
                        eprintln!(
                            "MEASURE {name}: loop tag {tag} grid counts {counts:?} ({total} chunks) got {} keys, {} invalid, e.g. {:?}",
                            keys.len(),
                            bad.len(),
                            &bad[..bad.len().min(6)]
                        );
                    }
                    match residency
                        .absorb(
                            keys.iter()
                                .copied()
                                .filter(|k| k.level() == *tag && k.chunk_index() < total),
                        )
                        .unwrap()
                    {
                        palace_core::gpu::PortableResidencyStep::Complete => {}
                        palace_core::gpu::PortableResidencyStep::Planned => complete = false,
                        palace_core::gpu::PortableResidencyStep::ExceedsPortableBound {
                            required_pages,
                        } => {
                            eprintln!(
                                "MEASURE {name}: level {levels:?} exceeds the pages ({required_pages} needed) after {iteration} iterations"
                            );
                            exceeded = true;
                        }
                        other => panic!("{other:?}"),
                    }
                }
                if exceeded {
                    levels = coarsen_levels(&levels, &counts).unwrap();
                    continue 'levels;
                }
                if complete {
                    let t = Instant::now();
                    let encoded = palace_png::encode_portable_frame_attachments(&frame);
                    let (png, pfm) = encoded.into_parts();
                    eprintln!(
                        "MEASURE {name}: PNG {} KB + PFM {} KB encode {:.1} ms; whole frame {:.0} ms",
                        png.len() / 1024,
                        pfm.map(|p| p.len()).unwrap_or(0) / 1024,
                        t.elapsed().as_secs_f64() * 1e3,
                        whole.elapsed().as_secs_f64() * 1e3
                    );
                    break 'levels;
                }
            }
        }
        // A second frame, camera nudged: the chunk cache should make it read nothing.
        let t = Instant::now();
        let nudged = NativePortableDrawRequest {
            orbit_x: 34,
            ..request
        };
        let (_, ray_table) = demand_driven_scene_camera_draw_with_rays(&session, nudged).unwrap();
        let (hits, misses, held, cached_words) = session.chunk_cache_stats();
        eprintln!(
            "MEASURE {name}: second frame (route, cache warm) {:.0} ms; cache hits {hits} misses {misses}, {held} chunks / {:.1} MiB",
            t.elapsed().as_secs_f64() * 1e3,
            cached_words as f64 * 4.0 / 1048576.0
        );
        let t = Instant::now();
        let picks: Vec<_> = ray_table
            .iter()
            .map(|ray| {
                newvolim_render::PickRay::new(
                    ray.origin().map(f64::from),
                    ray.direction().map(f64::from),
                )
                .unwrap()
            })
            .collect();
        eprintln!(
            "MEASURE {name}: display's unused PickRay conversion {} rays in {:.1} ms",
            picks.len(),
            t.elapsed().as_secs_f64() * 1e3
        );
        let preview = NativePortableDrawRequest {
            width: 280,
            height: 203,
            orbit_x: 38,
            ..request
        };
        let t = Instant::now();
        let _ = demand_driven_scene_camera_draw_with_rays(&session, preview).unwrap();
        eprintln!(
            "MEASURE {name}: interaction preview (route, cache warm) {:.0} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
        // The same dispatch twice: does the recorder's per-call pipeline creation dominate?
        let (input, table) = full_level_scene_inputs_fitting(&session, request)
            .map(|(i, t, _, _)| (i, t))
            .unwrap();
        for pass in 0..3 {
            let t = Instant::now();
            let _ = palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
            eprintln!(
                "MEASURE {name}: full-level dispatch pass {pass}: {:.1} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
        }
        let t = Instant::now();
        let (input, table, _) = full_level_scene_inputs(&session, nudged, &levels).unwrap();
        let plan_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let (frame, _, _) = palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
        let gpu_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let _ = palace_png::encode_portable_frame_attachments(&frame);
        eprintln!(
            "MEASURE {name}: warm phases plan+pages {plan_ms:.1} ms, GPU {gpu_ms:.1} ms, PNG+PFM {:.1} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
        // The browser's per-frame downloads.
        let t = Instant::now();
        let (plan, rays) = demand_scene_plan(&session, request, None).unwrap();
        let plan_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let words = newvolim_residency::ray_words(&rays);
        eprintln!(
            "MEASURE {name}: browser plan {plan_ms:.1} ms ({} bytes JSON), rays {} MB in {:.1} ms",
            serde_json::to_string(&plan).unwrap().len(),
            words.len() * 4 / 1000000,
            t.elapsed().as_secs_f64() * 1e3
        );
    }
}

/// The depth scale multiplies the opacity reference every route renders with: the plan the
/// browser receives and the reference the direct route computes both scale by it, and the
/// session refuses a scale outside its bounds.
#[test]
fn depth_scale_multiplies_the_opacity_reference_of_every_route() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 32,
        height: 24,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let (plan_at_one, _) = demand_scene_plan(&session, request, None).unwrap();
    let direct_at_one = scene_opacity_reference(&session, [3.0, 4.0, 12.0]).unwrap();
    assert!(
        (direct_at_one - 13.0 / 256.0).abs() < 1e-6,
        "diagonal / 256 at scale 1: {direct_at_one}"
    );
    assert_eq!(session.depth_scale(), 1.0);
    session.set_depth_scale(4.0).unwrap();
    let (plan_at_four, _) = demand_scene_plan(&session, request, None).unwrap();
    assert!(
        (plan_at_four.opacity_reference / plan_at_one.opacity_reference - 4.0).abs() < 1e-5,
        "{} vs {}",
        plan_at_four.opacity_reference,
        plan_at_one.opacity_reference
    );
    assert!(
        (scene_opacity_reference(&session, [3.0, 4.0, 12.0]).unwrap() / direct_at_one - 4.0).abs()
            < 1e-5
    );
    session.set_depth_scale(100.0).unwrap();
    let (plan_at_hundred, _) = demand_scene_plan(&session, request, None).unwrap();
    assert!(
        (plan_at_hundred.opacity_reference / plan_at_one.opacity_reference - 100.0).abs() < 1e-3
    );
    for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, 100.01] {
        assert!(session.set_depth_scale(bad).is_err(), "{bad} accepted");
    }
    assert_eq!(
        session.depth_scale(),
        100.0,
        "a refused scale leaves the old one"
    );
}

#[test]
fn plan_camera_expands_to_the_demand_routes_exact_ray_words() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    for (orbit_x, orbit_y, zoom) in [(0, 0, 1.0), (37, -21, 1.4), (-180, 63, 2.5)] {
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 43,
            height: 31,
            orbit_x,
            orbit_y,
            zoom,
        };
        for level in [0, 1] {
            let (plan, server_rays) = demand_scene_plan(&session, request, Some(&[level])).unwrap();
            let small_plan = demand_scene_plan_only(&session, request, Some(&[level])).unwrap();
            assert_eq!(plan, small_plan);
            let received: newvolim_residency::ScenePlan =
                serde_json::from_str(&serde_json::to_string(&small_plan).unwrap()).unwrap();
            assert_eq!(
                newvolim_residency::ray_words_for_plan(&received).unwrap(),
                newvolim_residency::ray_words(&server_rays),
                "camera {orbit_x}/{orbit_y} zoom {zoom} level {level}"
            );
        }
    }
    let angle = 0.5_f32;
    let oriented_request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: Some([0.0, -angle.sin(), 0.0, angle.cos()]),
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 43,
        height: 31,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let (plan, server_rays) = demand_scene_plan(&session, oriented_request, Some(&[0])).unwrap();
    let received: newvolim_residency::ScenePlan =
        serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
    assert_eq!(
        newvolim_residency::ray_words_for_plan(&received).unwrap(),
        newvolim_residency::ray_words(&server_rays)
    );
    let focused = NativePortableDrawRequest {
        focus_xyz: Some([0.2, 0.7, 0.4]),
        ..oriented_request
    };
    let (focused_plan, focused_rays) = demand_scene_plan(&session, focused, Some(&[0])).unwrap();
    assert_ne!(focused_plan.camera.origin_zyx, plan.camera.origin_zyx);
    let received: newvolim_residency::ScenePlan =
        serde_json::from_str(&serde_json::to_string(&focused_plan).unwrap()).unwrap();
    assert_eq!(
        newvolim_residency::ray_words_for_plan(&received).unwrap(),
        newvolim_residency::ray_words(&focused_rays)
    );
    // Above the scanline parallelism threshold, the native route must still emit the
    // browser's exact word sequence, including clipping and pixel order.
    let large_request = NativePortableDrawRequest {
        width: 320,
        height: 240,
        ..oriented_request
    };
    let (plan, server_rays) = demand_scene_plan(&session, large_request, Some(&[0])).unwrap();
    assert_eq!(
        newvolim_residency::ray_words_for_plan(&plan).unwrap(),
        newvolim_residency::ray_words(&server_rays)
    );
    let gradient = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/two-channel-gradient.ome.zarr");
    session.add_portable_image_layer(&gradient).unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 43,
        height: 31,
        orbit_x: 37,
        orbit_y: -21,
        zoom: 1.4,
    };
    let (plan, server_rays) = demand_scene_plan(&session, request, Some(&[1, 0])).unwrap();
    assert_eq!(plan.layers.len(), 2);
    assert_eq!(
        newvolim_residency::ray_words_for_plan(
            &demand_scene_plan_only(&session, request, Some(&[1, 0])).unwrap()
        )
        .unwrap(),
        newvolim_residency::ray_words(&server_rays),
        "the fitted first-layer camera clips to both layers' union box"
    );
}

/// Seen through the demand route on the adapter: a larger depth scale lets light through
/// deeper, so the accumulated opacity over the frame falls while the set of pixels that hit
/// the volume at all stays the same.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn depth_scale_lets_light_through_deeper_on_the_adapter() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 20,
        orbit_y: -10,
        zoom: 1.0,
    };
    let mut alphas = Vec::new();
    let mut hit_sets = Vec::new();
    for scale in [0.25_f32, 1.0, 4.0] {
        session.set_depth_scale(scale).unwrap();
        let (frame, _) = demand_driven_scene_camera_draw_with_rays(&session, request).unwrap();
        let alpha: f64 = frame
            .rgba
            .chunks_exact(4)
            .map(|px| px[3] as f64)
            .sum::<f64>()
            / (64.0 * 48.0);
        alphas.push(alpha);
        hit_sets.push(
            frame
                .first_opacity_distance
                .iter()
                .map(|d| d.is_finite())
                .collect::<Vec<_>>(),
        );
    }
    assert!(
        alphas[0] > alphas[1] && alphas[1] > alphas[2],
        "mean alpha must fall with depth scale: {alphas:?}"
    );
    assert_eq!(hit_sets[0], hit_sets[1]);
    assert_eq!(hit_sets[1], hit_sets[2]);
    eprintln!("mean alpha at scale 0.25 / 1 / 4: {alphas:?}");
}

/// The client residency loop assembles, from the plan and fetched chunk words alone, the
/// same nine bindings the server's demand route packs for the same demanded chunks —
/// pages, residency map, scene data and parameters word for word. Both sides absorb the
/// same keys (every other chunk of each channel's grid), so this pins the plan, the chunk
/// route and the client's page placement against the server's own assembly.
#[test]
fn client_residency_assembles_the_servers_dispatch_word_for_word() {
    // 256×256×64 in 64×64×32 chunks: 32 chunks of 131072 words; every other one demanded
    // is 16 chunks over two full pages, so placement across pages is exercised.
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(
        dir.path(),
        [(256, 256, 64), (128, 128, 32)],
        [1, 32, 64, 64],
    );
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 96,
        height: 64,
        orbit_x: 12,
        orbit_y: -7,
        zoom: 1.3,
    };
    let levels = vec![0];

    // Server side: absorb every other chunk into each loop, assemble, pack.
    let mut scene = prepare_demand_scene(&session, request, &levels).unwrap();
    let mut demanded_keys = Vec::new();
    for (layer_index, _, tag, residency) in scene.loops.iter_mut() {
        let counts = scene.layers[*layer_index].grid.counts_xyz();
        let keys: Vec<_> = (0..counts[0] * counts[1] * counts[2])
            .step_by(2)
            .map(|index| palace_core::gpu::PortableFeedbackKey::new(index, *tag).unwrap())
            .collect();
        demanded_keys.extend(keys.iter().map(|key| key.packed()));
        assert!(matches!(
            residency.absorb(keys).unwrap(),
            palace_core::gpu::PortableResidencyStep::Planned
        ));
    }
    let (server_input, server_table) = assemble_demand_scene(&session, &scene).unwrap();
    let server_dispatch =
        palace_core::gpu::scene_dvr_dispatch(&server_input, Some(&server_table), 4_096, 16)
            .unwrap();
    assert_eq!(demanded_keys.len(), 16, "half of the 32 level-zero chunks");
    assert_eq!(
        server_dispatch
            .pages
            .iter()
            .filter(|page| !page.is_empty())
            .count(),
        2,
        "two pages in use"
    );
    assert_eq!(
        server_dispatch.pages.iter().map(Vec::len).sum::<usize>(),
        16 * 64 * 64 * 32
    );

    // Client side: the plan over the wire, rays expanded locally, the keys through the
    // request buffer, the chunks through the chunk route, then the page assembly.
    let (plan, rays) = demand_scene_plan(&session, request, Some(&levels)).unwrap();
    let plan: newvolim_residency::ScenePlan =
        serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
    let local_rays = newvolim_residency::ray_words_for_plan(&plan).unwrap();
    assert_eq!(local_rays, newvolim_residency::ray_words(&rays));
    let mut client = newvolim_residency::ClientResidency::new(
        plan,
        &local_rays,
        newvolim_residency::ChunkCache::new(1 << 24),
    )
    .unwrap();
    let capacity = newvolim_residency::PAGE_TABLE_CAPACITY;
    let mut requests = vec![u32::MAX; capacity];
    for (slot, key) in demanded_keys.iter().enumerate() {
        requests[slot * 3 % capacity] = *key;
    }
    assert_eq!(
        client.absorb_requests(&requests).unwrap(),
        newvolim_residency::StepOutcome::Planned
    );
    let missing = client.missing_chunks();
    assert_eq!(missing.len(), demanded_keys.len());
    for request in &missing {
        let words = layer_chunk_words(
            &session,
            request.layer_id,
            request.level,
            request.source_index,
            &[request.chunk_xyz],
        )
        .unwrap()
        .remove(0);
        client.insert_chunk(request, words);
    }
    let client_dispatch = client.dispatch().unwrap();
    assert_eq!(client_dispatch.params, server_dispatch.params, "uniform");
    assert_eq!(
        client_dispatch.scene_data, server_dispatch.scene_data,
        "scene data and residency map"
    );
    assert_eq!(client_dispatch.rays, server_dispatch.rays, "rays");
    for page in 0..4 {
        assert_eq!(
            client_dispatch.pages[page], server_dispatch.pages[page],
            "page {page}"
        );
    }
    assert_eq!(client_dispatch, server_dispatch);
    assert_eq!(
        client
            .absorb_requests(&vec![u32::MAX; newvolim_residency::PAGE_TABLE_CAPACITY])
            .unwrap(),
        newvolim_residency::StepOutcome::Complete
    );
}

/// The client loop, driven on the local adapter with the session's reads for the chunk
/// route, converges to exactly the server's demand frame: colour and depth pixel for pixel,
/// and it fetched only the chunks the shader asked for.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn client_residency_loop_renders_the_servers_demand_frame() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 96,
        height: 64,
        orbit_x: 12,
        orbit_y: -7,
        zoom: 1.3,
    };
    let size = FrameSize::new(96, 64).unwrap();
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [12, -7],
        zoom: 1.3,
    };
    let levels = demand_scene_levels(&session, size, controls).unwrap();
    let (server_frame, _) =
        demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &levels).unwrap();

    let (plan, rays) = demand_scene_plan(&session, request, Some(&levels)).unwrap();
    let local_rays = newvolim_residency::ray_words_for_plan(&plan).unwrap();
    assert_eq!(local_rays, newvolim_residency::ray_words(&rays));
    let mut client = newvolim_residency::ClientResidency::new(
        plan,
        &local_rays,
        newvolim_residency::ChunkCache::new(1 << 24),
    )
    .unwrap();
    let mut fetched = 0_usize;
    let mut frame = None;
    for _ in 0..=newvolim_residency::MAX_ITERATIONS {
        let (input, table) = client.assemble().unwrap();
        let (attachments, _, requests) =
            palace_demand_scene_on_adapter(&session, &input, &table).expect("local adapter");
        match client.absorb_requests(&requests).unwrap() {
            newvolim_residency::StepOutcome::Complete => {
                frame = Some(attachments);
                break;
            }
            newvolim_residency::StepOutcome::Planned => {
                for missing in client.missing_chunks() {
                    let words = layer_chunk_words(
                        &session,
                        missing.layer_id,
                        missing.level,
                        missing.source_index,
                        &[missing.chunk_xyz],
                    )
                    .unwrap()
                    .remove(0);
                    client.insert_chunk(&missing, words);
                    fetched += 1;
                }
            }
            other => panic!("{other:?}"),
        }
    }
    let frame = frame.expect("the client loop converges");
    assert_eq!(frame.width, server_frame.width);
    assert_eq!(frame.rgba, server_frame.rgba, "colour");
    assert_eq!(
        frame.first_opacity_distance, server_frame.first_opacity_distance,
        "depth"
    );
    let total_chunks: usize = client
        .plan()
        .layers
        .iter()
        .map(|layer| {
            let grid = palace_core::gpu::PortableChunkGrid::new(
                layer.dimensions_xyz,
                layer.chunk_shape_xyz,
            )
            .unwrap();
            let counts = grid.counts_xyz();
            (counts[0] * counts[1] * counts[2]) as usize * layer.channels.len()
        })
        .sum();
    assert!(
        fetched > 0 && fetched <= total_chunks,
        "fetched {fetched} of {total_chunks}"
    );
    eprintln!("client residency fetched {fetched} of {total_chunks} chunks");
}

/// The camera's orbit is a screen drag: a horizontal drag yaws about the screen-vertical
/// axis and a vertical drag pitches about the screen-horizontal axis, with the near face
/// following the pointer. Measured by projecting physical points through
/// `palace_frame`'s camera on the cells3d fixture (128×128×32 voxels at 0.26/0.26/0.29):
/// under a yaw the point on the vertical axis stays put and the near point moves right for
/// a rightward drag; under a pitch the point on the horizontal axis stays put and the near
/// point moves down for a downward drag. Every route derives its rays from this camera,
/// so the page's `dx → orbitX, dy → orbitY` is right only if this holds.
#[test]
fn horizontal_orbit_yaws_and_vertical_orbit_pitches() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let size = FrameSize::new(400, 300).unwrap();
    let project = |orbit: [i32; 2], point: [f32; 3]| -> [f32; 2] {
        project_point_for_local_zarr(
            &root,
            size,
            CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: orbit,
                zoom: 1.0,
            },
            point,
        )
        .unwrap()
        .expect("the point is in front of the camera")
        .pixel
    };
    // Physical zyx: the centre and points displaced along image x, image y and toward the
    // camera (+z is the near side at rest: the fitted eye sits on +z looking at the centre).
    let centre = [4.64_f32, 16.64, 16.64];
    let plus_x = [4.64, 16.64, 29.952];
    let plus_y = [4.64, 29.952, 16.64];
    let near = [8.352, 16.64, 16.64];
    let close = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
    let rest = project([0, 0], centre);
    assert!(
        close(rest, [199.5, 149.5]),
        "the centre is mid-frame: {rest:?}"
    );
    assert!(
        close(project([0, 0], near), rest),
        "the near point is on the view axis at rest"
    );
    let rest_x = project([0, 0], plus_x);
    let rest_y = project([0, 0], plus_y);
    assert!(
        (rest_x[1] - rest[1]).abs() < 0.01 && rest_x[0] > rest[0] + 50.0,
        "+x is to the right: {rest_x:?}"
    );
    assert!(
        (rest_y[0] - rest[0]).abs() < 0.01 && rest_y[1] < rest[1] - 50.0,
        "+y is up: {rest_y:?}"
    );

    // Horizontal drag to the right: a yaw. The vertical-axis point stays; +x moves along the
    // horizontal axis; the near face moves right.
    assert!(
        close(project([200, 0], plus_y), rest_y),
        "yaw keeps the vertical axis: {:?}",
        project([200, 0], plus_y)
    );
    let yawed_x = project([200, 0], plus_x);
    assert!(
        (yawed_x[1] - rest[1]).abs() < 0.01 && yawed_x[0] < rest_x[0],
        "yaw moves +x along the horizontal: {yawed_x:?}"
    );
    let yawed_near = project([200, 0], near);
    assert!(
        yawed_near[0] > rest[0] + 10.0 && (yawed_near[1] - rest[1]).abs() < 0.01,
        "near face follows a right drag: {yawed_near:?}"
    );

    // Vertical drag downward: a pitch. The horizontal-axis point stays; the near face moves down.
    assert!(
        close(project([0, 200], plus_x), rest_x),
        "pitch keeps the horizontal axis: {:?}",
        project([0, 200], plus_x)
    );
    let pitched_near = project([0, 200], near);
    assert!(
        pitched_near[1] > rest[1] + 10.0 && (pitched_near[0] - rest[0]).abs() < 0.01,
        "near face follows a down drag: {pitched_near:?}"
    );
    assert!(
        close(project([0, 0], centre), project([200, 200], centre)),
        "the centre never moves"
    );

    // A true rotation, not a nudge: a half turn (π / 0.01 rad per pixel = 314 px) shows the
    // volume from behind, so +x is mirrored to the left and the near face is now the far
    // one; a quarter turn puts +x on the view axis. The tilt is clamped short of the poles,
    // so an absurd vertical drag still yields a camera.
    let half_turn = project([314, 0], plus_x);
    assert!(
        half_turn[0] < rest[0] - 50.0 && (half_turn[1] - rest[1]).abs() < 0.5,
        "half turn mirrors +x: {half_turn:?}"
    );
    let quarter_turn = project([157, 0], plus_x);
    assert!(
        (quarter_turn[0] - rest[0]).abs() < 1.0 && (quarter_turn[1] - rest[1]).abs() < 0.5,
        "quarter turn puts +x on the view axis: {quarter_turn:?}"
    );
    let near_behind = project_point_for_local_zarr(
        &root,
        size,
        CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [314, 0],
            zoom: 1.0,
        },
        near,
    )
    .unwrap()
    .unwrap();
    let near_front = project_point_for_local_zarr(
        &root,
        size,
        CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 1.0,
        },
        near,
    )
    .unwrap()
    .unwrap();
    assert!(
        near_behind.ray_distance > near_front.ray_distance + 1.0,
        "the near face is far after a half turn"
    );
    assert!(
        project_point_for_local_zarr(
            &root,
            size,
            CameraControls {
                focus_xyz: None,
                orientation: None,
                orbit_delta: [0, 2000],
                zoom: 1.0
            },
            centre
        )
        .unwrap()
        .is_some(),
        "tilt is clamped"
    );
}

#[test]
fn quaternion_camera_keeps_drag_axes_and_rotates_past_the_pole() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let size = FrameSize::new(400, 300).unwrap();
    let centre = [4.64_f32, 16.64, 16.64];
    let near = [8.352_f32, 16.64, 16.64];
    let project = |orientation: [f32; 4], point| {
        project_point_for_local_zarr(
            &root,
            size,
            CameraControls {
                focus_xyz: None,
                orientation: Some(orientation),
                orbit_delta: [0, 0],
                zoom: 1.0,
            },
            point,
        )
        .unwrap()
        .unwrap()
        .pixel
    };
    let identity = [0.0, 0.0, 0.0, 1.0];
    let rest = project(identity, centre);
    let angle = 0.5_f32;
    let right = [0.0, -angle.sin(), 0.0, angle.cos()];
    let down = [-angle.sin(), 0.0, 0.0, angle.cos()];
    let moved_right = project(right, near);
    let moved_down = project(down, near);
    assert!(
        moved_right[0] > rest[0] + 10.0 && (moved_right[1] - rest[1]).abs() < 0.1,
        "right drag: {moved_right:?}"
    );
    assert!(
        moved_down[1] > rest[1] + 10.0 && (moved_down[0] - rest[0]).abs() < 0.1,
        "down drag: {moved_down:?}"
    );
    // A vertical half-turn remains valid and retains a rotatable screen-horizontal axis.
    let flipped = [-1.0, 0.0, 0.0, 0.0];
    let flipped_and_turned = [-right[3], 0.0, -right[1], 0.0];
    let geometry = [32, 128, 128];
    let spacing = [0.29, 0.26, 0.26];
    let basis = |orientation| {
        palace_frame::camera_ray_basis_for_geometry(
            geometry,
            spacing,
            CameraControls {
                focus_xyz: None,
                orientation: Some(orientation),
                orbit_delta: [0, 0],
                zoom: 1.0,
            },
        )
        .unwrap()
    };
    let at_pole = basis(flipped);
    let after_turn = basis(flipped_and_turned);
    assert!(
        at_pole.origin[0] < after_turn.origin[0] - 1.0,
        "horizontal drag still moves the eye after a vertical half-turn"
    );
    assert!(at_pole.up.iter().all(|value| value.is_finite()));
    assert!((project(flipped, centre)[0] - rest[0]).abs() < 0.1);
}

#[test]
fn coarsen_levels_steps_every_layer_that_can_and_stops_at_the_coarsest() {
    assert_eq!(coarsen_levels(&[0, 1], &[3, 3]), Some(vec![1, 2]));
    // A layer at its coarsest stays; the other still moves.
    assert_eq!(coarsen_levels(&[0, 2], &[3, 3]), Some(vec![1, 2]));
    // Nobody can move: the caller must stop.
    assert_eq!(coarsen_levels(&[2, 2], &[3, 3]), None);
    assert_eq!(coarsen_levels(&[0], &[1]), None);
    assert_eq!(coarsen_levels(&[], &[]), None);
}

#[test]
fn combined_source_page_overflow_retries_existing_pyramids() {
    let dir = tempfile::tempdir().unwrap();
    let root =
        chunked_two_level_store(dir.path(), [(128, 128, 192), (64, 64, 96)], [1, 32, 64, 64]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session
        .add_portable_image_layer_instance(&root, "copy".into(), "r1".into(), "comparison".into())
        .unwrap();
    assert_eq!(demand_scene_level_counts(&session).unwrap(), vec![2, 2]);
    let request = NativePortableDrawRequest {
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 16,
        height: 12,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 0.5,
        focus_xyz: None,
        orientation: None,
    };
    let error =
        crate::render::demand_runtime::execute::full_level_scene_inputs(&session, request, &[0, 0])
            .unwrap_err();
    assert!(
        error.is_resource_bound(),
        "combined overflow must retain its retryable kind: {error}"
    );
    let (_, _, _, levels) =
        crate::render::demand::full_level_scene_inputs_fitting(&session, request).unwrap();
    assert_eq!(levels, vec![1, 1]);
}

/// A two-level store whose level zero needs more than the four static pages while level
/// one fits: 1 channel, 512×512×40 uint16 (10.5 M words, 40 MiB) over 256×256×20 (5 MiB).
fn oversized_two_level_store(dir: &std::path::Path) -> std::path::PathBuf {
    chunked_two_level_store(dir, [(512, 512, 40), (256, 256, 20)], [1, 20, 128, 128])
}

/// A two-level single-channel uint16 store of the given (x, y, z) shapes with one chunk
/// shape (c, z, y, x), a smooth ramp with a bright core.
fn chunked_two_level_store(
    dir: &std::path::Path,
    shapes: [(u64, u64, u64); 2],
    chunk: [u64; 4],
) -> std::path::PathBuf {
    use std::sync::Arc;
    use zarrs::{
        array::{codec, ArrayBuilder, DataType, FillValue},
        array_subset::ArraySubset,
        filesystem::FilesystemStore,
    };
    let root = dir.join("oversized.zarr");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0,1.0]}]},{"path":"1","coordinateTransformations":[{"type":"scale","scale":[1.0,2.0,2.0,2.0]}]}]}],"omero":{"channels":[{"active":true,"color":"FFFFFF","window":{"start":0,"end":4000,"min":0,"max":65535}}]}}}"#,
        )
        .unwrap();
    let store = Arc::new(FilesystemStore::new(&root).unwrap());
    for (path, (sx, sy, sz)) in [("/0", shapes[0]), ("/1", shapes[1])] {
        let mut builder = ArrayBuilder::new(
            vec![1, sz, sy, sx],
            DataType::UInt16,
            chunk.to_vec().try_into().unwrap(),
            FillValue::from(0_u16),
        );
        builder.bytes_to_bytes_codecs(vec![Arc::new(codec::ZstdCodec::new(1, false))]);
        let array = builder.build(store.clone(), path).unwrap();
        array.store_metadata().unwrap();
        // A smooth ramp with a bright core, so the volume is not empty at either level.
        let mut values = Vec::with_capacity((sx * sy * sz) as usize);
        for z in 0..sz {
            for y in 0..sy {
                for x in 0..sx {
                    let dx = x as f64 / sx as f64 - 0.5;
                    let dy = y as f64 / sy as f64 - 0.5;
                    let dz = z as f64 / sz as f64 - 0.5;
                    let r = (dx * dx + dy * dy + dz * dz).sqrt();
                    values.push(((1.0 - r.min(0.5) * 2.0) * 4000.0) as u16);
                }
            }
        }
        array
            .store_array_subset_elements::<u16>(
                &ArraySubset::new_with_shape(vec![1, sz, sy, sx]),
                &values,
            )
            .unwrap();
    }
    root
}

/// Metadata only, no chunk written: one level shaped like the clearmap autofluorescence store
/// (1030×2387×1422 uint16 in 160×640×640 shards). The guards must refuse it without reading
/// a chunk, so the missing chunk files are never noticed.
fn huge_shard_single_level_store(dir: &std::path::Path) -> std::path::PathBuf {
    use std::sync::Arc;
    use zarrs::{
        array::{ArrayBuilder, DataType, FillValue},
        filesystem::FilesystemStore,
    };
    let root = dir.join("huge-shards.zarr");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0]}]}]}]}}"#,
        )
        .unwrap();
    let store = Arc::new(FilesystemStore::new(&root).unwrap());
    ArrayBuilder::new(
        vec![1030, 2387, 1422],
        DataType::UInt16,
        vec![160_u64, 640, 640].try_into().unwrap(),
        FillValue::from(0_u16),
    )
    .build(store, "/0")
    .unwrap()
    .store_metadata()
    .unwrap();
    root
}

/// The real clearmap store after a pyramid was added in place: level 0 keeps its
/// 160×640×640 shards, levels 1–4 are unsharded 32×128×128 chunks with half-voxel
/// translations. The live store has since been rechunked, so this reads the kept copy of
/// that layout. Read-only; skipped on machines without the store.
#[test]
fn real_clearmap_store_with_added_levels_renders_from_its_coarse_levels() {
    let root = std::path::Path::new(
        "/husky/otherdataset/teresa-clearmap-old-sharded/osf-cztq2/autofluorescence.zarr",
    );
    if !root.join("4/zarr.json").is_file() {
        eprintln!("skipped: {} is not available", root.display());
        return;
    }
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let storage = session.layer_channels()[0].storage.clone().unwrap();
    assert_eq!(storage.levels, 5);
    assert_eq!(storage.finest_3d_level, Some(1));
    assert!(storage.overview_3d);
    assert_eq!(storage.three_d_error, None);
    assert_eq!(storage.two_d_error, None);
    assert_eq!(session.three_d_unrenderable(), None);

    // 3D: fitted and zoomed in, the demand plan never picks level 0's oversized shards.
    for zoom in [0.25, 1.0, 4.0] {
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0; 3],
            extent_xyz: [1; 3],
            width: 512,
            height: 512,
            orbit_x: 0,
            orbit_y: 0,
            zoom,
        };
        let plan = demand_scene_plan_only(&session, request, None).unwrap();
        assert!(
            plan.layers[0].level >= 1,
            "zoom {zoom}: level {}",
            plan.layers[0].level
        );
    }

    // 2D, fitted (zoomed out): a coarse level is chosen and the view is within budget.
    let base = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .unwrap()
        .remove(0);
    let shape0 = [1422, 2387, 1030];
    let centre = [711_u32, 1193, 515];
    // An 800×600 pane asks for level 0 in XZ (level 1 is 711 voxels wide), whose 21
    // crossed shards would decode 2.75 GB; the planner steps that plane to level 1.
    let screen = plan_orthogonal_view_plane(
        &session,
        &base,
        shape0,
        centre,
        centre.map(|value| value as f64 + 0.5),
        [800, 600],
        1.0,
        1,
    )
    .unwrap();
    assert_eq!(screen.level, 0);
    let plans = plan_orthogonal_views_within_budget(
        &session,
        &base,
        shape0,
        centre,
        centre.map(|value| value as f64 + 0.5),
        [800, 600],
        &[(0, 1.0), (1, 1.0), (2, 1.0)],
    )
    .unwrap();
    let levels = plans.iter().map(|plan| plan.level).collect::<Vec<_>>();
    assert!(levels.iter().all(|&level| level >= 1), "{levels:?}");
    check_orthogonal_view_decode(&session, &plans).unwrap();
    // And the fitted views render (decoding only the coarse levels' small chunks).
    let (pngs, _) =
        portable_orthogonal_slice_pngs_for_view(&session, None, [256, 256], [1.0; 3], None)
            .unwrap();
    assert!(pngs.iter().all(|png| !png.is_empty()));
}

#[test]
fn huge_shards_without_a_pyramid_are_refused_up_front_in_3d_and_2d() {
    use crate::render_budget::{UNRENDERABLE_2D, UNRENDERABLE_3D};
    let dir = tempfile::tempdir().unwrap();
    let root = huge_shard_single_level_store(dir.path());
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();

    let storage = session.layer_channels()[0].storage.clone().unwrap();
    assert_eq!(storage.levels, 1);
    assert!(!storage.pyramid);
    assert_eq!(storage.level0_chunk_zyx, [160, 640, 640]);
    assert_eq!(storage.finest_3d_level, None);

    let reason = session.three_d_unrenderable().unwrap();
    assert!(reason.starts_with(UNRENDERABLE_3D), "{reason}");
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 64,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    // Every 3D entry point refuses with the same reason, before any route is tried.
    let display = scene_route_frame_for_display(&session, request)
        .err()
        .unwrap();
    assert_eq!(display, reason);
    let plan = demand_scene_plan_only(&session, request, None)
        .err()
        .unwrap();
    assert_eq!(plan, reason.into());

    // A fitted 2D view crosses 48 distinct shards (6.3 GB); a zoomed-in one stays under the
    // budget. Only the plans are checked: decoding even a few such shards is slow.
    let fitted =
        portable_orthogonal_slice_pngs_for_view(&session, None, [256, 256], [1.0; 3], None)
            .err()
            .unwrap();
    assert_eq!(fitted.kind(), PortableRenderFailureKind::Unrenderable);
    assert!(fitted.message().starts_with(UNRENDERABLE_2D), "{fitted}");
    assert!(fitted.message().contains("48 chunks"), "{fitted}");
    let base = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .unwrap()
        .remove(0);
    let shape0 = [1422, 2387, 1030];
    let centre = [711, 1193, 515];
    let zoomed = (0..3)
        .map(|plane| {
            plan_orthogonal_view_plane(
                &session,
                &base,
                shape0,
                centre,
                centre.map(|value| value as f64 + 0.5),
                [64, 64],
                16.0,
                plane,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(check_orthogonal_view_decode(&session, &zoomed).is_ok());
}

/// The browser packet's full-level planning steps coarser the same way: the camera wants
/// level zero, level zero alone is refused, and the fitting planner settles on level one.
/// CPU only — planning and page assembly touch no adapter.
#[test]
fn full_level_planning_coarsens_the_level_when_the_pages_cannot_hold_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = oversized_two_level_store(dir.path());
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 640,
        height: 480,
        orbit_x: 30,
        orbit_y: -20,
        zoom: 1.0,
    };
    let refused = full_level_scene_inputs(&session, request, &[0]).unwrap_err();
    assert_eq!(refused.kind(), PortableRenderFailureKind::ResourceBound);
    assert!(
        refused.message().starts_with(DEMAND_EXCEEDS_PAGE_BOUND),
        "{refused}"
    );
    let (_, _, rays, levels) = full_level_scene_inputs_fitting(&session, request).unwrap();
    assert_eq!(levels, vec![1]);
    assert_eq!(rays.len(), 640 * 480);
    // The first assembly cached the exact full-level plan. Repeating it must reuse those
    // pages rather than feeding resident keys back to the feedback loop as fresh misses.
    let (_, _, repeated_rays, repeated_levels) =
        full_level_scene_inputs_fitting(&session, request).unwrap();
    assert_eq!(repeated_levels, levels);
    assert_eq!(repeated_rays.len(), rays.len());
}

/// At a pane-sized frame the camera picks level zero, whose working set exceeds the four
/// pages; the demand route must step to level one and render there rather than decline.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn demand_route_coarsens_the_level_when_the_pages_cannot_hold_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = oversized_two_level_store(dir.path());
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 640,
        height: 480,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let size = FrameSize::new(640, 480).unwrap();
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [0, 0],
        zoom: 1.0,
    };
    assert_eq!(
        demand_scene_levels(&session, size, controls).unwrap(),
        vec![0],
        "the camera wants level zero"
    );
    let at_zero =
        demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &[0]).unwrap_err();
    assert_eq!(at_zero.kind(), PortableRenderFailureKind::ResourceBound);
    assert!(
        at_zero.message().starts_with(DEMAND_EXCEEDS_PAGE_BOUND),
        "{at_zero}"
    );
    let (attachments, rays) = demand_driven_scene_camera_draw_with_rays(&session, request).unwrap();
    assert_eq!(rays.len(), 640 * 480);
    let hits = attachments
        .first_opacity_distance
        .iter()
        .filter(|d| d.is_finite())
        .count();
    assert!(
        hits > 640 * 480 / 10,
        "the coarser level still renders the volume: {hits} hits"
    );
    let frame = scene_route_frame(&session, request).unwrap();
    assert_eq!(frame.renderer, RouteRenderer::Demand);
}

/// A store whose every voxel has a unique value: `v = 256 * (x + 8 * y + 64 * z)` for an
/// 8×8×4 volume, one channel, white, window 0..65535, so a slice pixel's red byte is the
/// voxel index and the mapping from pixel to voxel is read straight off the image.
fn unique_voxel_store(dir: &std::path::Path) -> std::path::PathBuf {
    use std::sync::Arc;
    use zarrs::{
        array::{ArrayBuilder, DataType, FillValue},
        array_subset::ArraySubset,
        filesystem::FilesystemStore,
    };
    let root = dir.join("unique.zarr");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
            root.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0,1.0]}]}]}],"omero":{"channels":[{"active":true,"color":"FFFFFF","window":{"start":0,"end":65535,"min":0,"max":65535}}]}}}"#,
        )
        .unwrap();
    let (sx, sy, sz) = (8_u64, 8_u64, 4_u64);
    let mut values = Vec::new();
    for z in 0..sz {
        for y in 0..sy {
            for x in 0..sx {
                values.push((256 * (x + sx * y + sx * sy * z)) as u16);
            }
        }
    }
    let store = Arc::new(FilesystemStore::new(&root).unwrap());
    let array = ArrayBuilder::new(
        vec![1, sz, sy, sx],
        DataType::UInt16,
        vec![1, 2, 4, 4].try_into().unwrap(),
        FillValue::from(0_u16),
    )
    .build(store, "/0")
    .unwrap();
    array.store_metadata().unwrap();
    array
        .store_array_subset_elements::<u16>(
            &ArraySubset::new_with_shape(vec![1, sz, sy, sx]),
            &values,
        )
        .unwrap();
    root
}

#[test]
fn orthogonal_profiles_decode_float_and_signed_pyramid_samples() {
    // Every XYZ coordinate has a distinct fractional or signed value. Test every plane,
    // border chunks and both native/coarse levels against the original numeric samples.
    for dtype in ["<f4", "<i2", "<u2"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
        std::fs::write(root.join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"},{"path":"1"}]}]}"#).unwrap();
        let sample = |xyz: [u64; 3]| {
            let base = (xyz[0] + 10 * xyz[1] + 100 * xyz[2]) as f32;
            if dtype == "<f4" {
                base + 0.25
            } else if dtype == "<i2" {
                base - 100.
            } else {
                base
            }
        };
        for level in 0..2 {
            let shape = if level == 0 { [5, 7, 9] } else { [3, 4, 5] };
            let array = root.join(level.to_string());
            std::fs::create_dir_all(&array).unwrap();
            std::fs::write(
                array.join(".zarray"),
                serde_json::to_vec(&serde_json::json!({
                    "zarr_format":2,"shape":shape,"chunks":[2,3,4],"dtype":dtype,
                    "compressor":null,"fill_value":0,"order":"C","filters":null
                }))
                .unwrap(),
            )
            .unwrap();
            for cz in 0..(shape[0] + 1) / 2 {
                for cy in 0..(shape[1] + 2) / 3 {
                    for cx in 0..(shape[2] + 3) / 4 {
                        let mut bytes = Vec::new();
                        for z in 0..2 {
                            for y in 0..3 {
                                for x in 0..4 {
                                    let value = sample([cx * 4 + x, cy * 3 + y, cz * 2 + z]);
                                    match dtype {
                                        "<f4" => bytes.extend_from_slice(&value.to_le_bytes()),
                                        "<i2" => {
                                            bytes.extend_from_slice(&(value as i16).to_le_bytes())
                                        }
                                        _ => bytes.extend_from_slice(&(value as u16).to_le_bytes()),
                                    }
                                }
                            }
                        }
                        std::fs::write(array.join(format!("{cz}.{cy}.{cx}")), bytes).unwrap();
                    }
                }
            }
        }
        let mut session = LocalSession::default();
        session.open_local_omezarr(root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        for level in 0..2 {
            for plane in [
                OrthogonalPlane::Xy,
                OrthogonalPlane::Xz,
                OrthogonalPlane::Yz,
            ] {
                let shape0 = [9u64, 7, 5];
                let shape = if level == 0 { shape0 } else { [5u64, 4, 3] };
                let (ha, va, _) = plane.frame().axis_indices();
                let end = [(shape[ha] - 1) as f64, (shape[va] - 1) as f64];
                let end0 = [
                    end[0] * shape0[ha] as f64 / shape[ha] as f64,
                    end[1] * shape0[va] as f64 / shape[va] as f64,
                ];
                let profile = portable_plane_line_profile(
                    &session,
                    plane,
                    level,
                    [0., 0.],
                    end0,
                    0.,
                    &[0],
                    64,
                )
                .unwrap();
                let values = &profile.channels[0].values;
                assert_eq!(values[0], sample([0, 0, 0]));
                assert_eq!(
                    *values.last().unwrap(),
                    sample(
                        plane
                            .frame()
                            .plane_to_xyz([end[0] as u64, end[1] as u64], 0)
                    )
                );
            }
        }
    }
}
fn surface_opacity_test_input(opacity: f32) -> palace_core::gpu::PortableAnnotationCompositeInput {
    use palace_core::gpu::*;
    let frame = PortableFrameAttachments::new(
        3,
        1,
        vec![20, 40, 60, 255, 40, 80, 120, 128, 0, 0, 0, 0],
        vec![2.0, 2.0, 0.5],
    )
    .unwrap();
    let primitives = (0..3)
        .map(|x| {
            ProjectedAnnotationPrimitive::point(1, [255, 0, 0], 0.1, [x as f32, 0.0, 1.0])
                .unwrap()
                .with_opacity(opacity)
                .unwrap()
        })
        .collect();
    PortableAnnotationCompositeInput::new(frame, primitives).unwrap()
}
#[test]
fn surface_opacity_blends_preserves_depth_and_keeps_legacy_opaque_encoding() {
    for opacity in [0.0, 0.25, 0.5, 1.0] {
        let input = surface_opacity_test_input(opacity);
        let frame = input.composite_cpu().unwrap();
        let a = input.primitives()[0].opacity();
        assert_eq!(frame.rgba[0], (255.0 * a + 20.0 * (1.0 - a)).round() as u8);
        assert_eq!(frame.rgba[1], (40.0 * (1.0 - a)).round() as u8);
        assert_eq!(frame.rgba[3], 255);
        let dst_a = 128.0 / 255.0;
        let out_a = a + dst_a * (1.0 - a);
        assert_eq!(
            frame.rgba[4],
            ((255.0 * a + 40.0 * dst_a * (1.0 - a)) / out_a).round() as u8
        );
        assert_eq!(frame.rgba[7], (out_a * 255.0).round() as u8);
        assert_eq!(
            &frame.rgba[8..12],
            &[0, 0, 0, 0],
            "occluded surface does not paint"
        );
        assert_eq!(
            frame.first_opacity_distance,
            input.frame().first_opacity_distance
        );
    }
    let opaque =
        palace_core::gpu::ProjectedAnnotationPrimitive::point(1, [1, 2, 3], 1., [0., 0., 0.])
            .unwrap();
    assert_eq!(opaque.words()[2], 0x00010203);
    assert!(opaque.with_opacity(-1.).is_none());
    assert!(opaque.with_opacity(f32::NAN).is_none());
}
#[test]
#[ignore = "requires a local WGPU adapter"]
fn surface_opacity_gpu_matches_cpu() {
    let session = LocalSession::default();
    for opacity in [0.0, 0.25, 0.5, 1.0] {
        let input = surface_opacity_test_input(opacity);
        let cpu = input.composite_cpu().unwrap();
        let gpu =
            palace_annotation_composite_on_adapter(&session, &input).expect("WGPU annotation pass");
        assert_eq!(gpu.rgba, cpu.rgba);
        assert_eq!(gpu.first_opacity_distance, cpu.first_opacity_distance);
    }
}
#[test]
fn line_profiles_permute_plane_coordinates_without_changing_voxel_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = unique_voxel_store(dir.path());
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let cases = [
        (
            OrthogonalPlane::Xy,
            [0.0, 0.0],
            [7.0, 7.0],
            2.0,
            [0.0, 0.0, 2.0],
            [7.0, 7.0, 2.0],
        ),
        (
            OrthogonalPlane::Xz,
            [0.0, 0.0],
            [7.0, 3.0],
            5.0,
            [0.0, 5.0, 0.0],
            [7.0, 5.0, 3.0],
        ),
        (
            OrthogonalPlane::Yz,
            [0.0, 0.0],
            [7.0, 3.0],
            3.0,
            [3.0, 0.0, 0.0],
            [3.0, 7.0, 3.0],
        ),
    ];
    for (plane, from, to, cut, first, last) in cases {
        let profile =
            portable_plane_line_profile(&session, plane, 0, from, to, cut, &[0], 64).unwrap();
        assert_eq!(profile.plane, plane);
        assert_eq!(profile.samples.first().unwrap().xyz.map(f64::from), first);
        assert_eq!(profile.samples.last().unwrap().xyz.map(f64::from), last);
        let voxel_value = |xyz: [f64; 3]| 256.0 * (xyz[0] + 8.0 * xyz[1] + 64.0 * xyz[2]);
        assert_eq!(profile.channels[0].values[0] as f64, voxel_value(first));
        assert_eq!(
            *profile.channels[0].values.last().unwrap() as f64,
            voxel_value(last)
        );
    }
}

/// Pixel → voxel of the portable orthogonal slices, measured, not assumed.
#[test]
fn portable_orthogonal_slice_pixels_map_to_voxels_as_documented() {
    let dir = tempfile::tempdir().unwrap();
    let root = unique_voxel_store(dir.path());
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let slices = portable_orthogonal_slices(&session, Some([2, 5, 3])).unwrap();
    assert_eq!(slices.voxel_shape_xyz, [8, 8, 4]);
    // The slice is straight-alpha: RGB is the channel colour (white) and alpha the
    // windowed value, `round(256·index · 255 / 65535)`, so the alpha byte decodes to the
    // voxel index `x + 8y + 64z` after undoing that scale.
    let voxel_of = |rgba: &[u8], width: u32, col: u32, row: u32| -> (u32, u32, u32) {
        let at = ((row * width + col) * 4) as usize;
        assert_eq!(&rgba[at..at + 3], &[255, 255, 255], "white channel colour");
        let index = (rgba[at + 3] as f64 * 65535.0 / 255.0 / 256.0).round() as u32;
        (index % 8, (index / 8) % 8, index / 64)
    };
    let [(xy_w, xy_h, ref xy), (xz_w, xz_h, ref xz), (yz_w, yz_h, ref yz)] = slices.planes;
    // The documented contract: XY is x across and y down at the crosshair z; XZ is x across
    // and z down at the crosshair y; YZ is y across and z down at the crosshair x.
    assert_eq!((xy_w, xy_h, xz_w, xz_h, yz_w, yz_h), (8, 8, 8, 4, 8, 4));
    for row in 0..8 {
        for col in 0..8 {
            assert_eq!(
                voxel_of(xy, xy_w, col, row),
                (col, row, 3),
                "XY pixel ({col},{row})"
            );
        }
    }
    for row in 0..4 {
        for col in 0..8 {
            assert_eq!(
                voxel_of(xz, xz_w, col, row),
                (col, 5, row),
                "XZ pixel ({col},{row})"
            );
            assert_eq!(
                voxel_of(yz, yz_w, col, row),
                (2, col, row),
                "YZ pixel ({col},{row})"
            );
        }
    }
}

/// The three orthogonal slices agree with one another voxel for voxel: the XY slice's row
/// at the crosshair y and the XZ slice's row at the crosshair z both sample the voxels
/// (x, y_c, z_c), so they must be the same pixels; likewise XZ/YZ along z at x_c. The
/// planes have the level's dimensions and the crosshair is clamped into the volume.
#[test]
fn portable_orthogonal_slices_agree_across_planes_and_report_their_level() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/two-channel-gradient.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let slices = portable_orthogonal_slices(&session, Some([5, 7, 3])).unwrap();
    let shape = slices.voxel_shape_xyz;
    assert_eq!(
        slices.level, 0,
        "the fixture's level zero fits the page budget"
    );
    assert_eq!(slices.crosshair_xyz, [5, 7, 3]);
    let [(xy_w, xy_h, ref xy), (xz_w, xz_h, ref xz), (yz_w, yz_h, ref yz)] = slices.planes;
    assert_eq!((xy_w, xy_h), (shape[0], shape[1]));
    assert_eq!((xz_w, xz_h), (shape[0], shape[2]));
    assert_eq!((yz_w, yz_h), (shape[1], shape[2]));
    let pixel = |rgba: &[u8], width: u32, x: u32, y: u32| {
        let at = ((y * width + x) * 4) as usize;
        rgba[at..at + 4].to_vec()
    };
    let mut distinct = std::collections::HashSet::new();
    for x in 0..shape[0] {
        // (x, 7, 3): XY slice at z=3 row 7; XZ slice at y=7 row 3.
        assert_eq!(
            pixel(xy, xy_w, x, 7),
            pixel(xz, xz_w, x, 3),
            "x={x}: XY and XZ disagree"
        );
        distinct.insert(pixel(xy, xy_w, x, 7));
    }
    for z in 0..shape[2] {
        // (5, 7, z): XZ slice at y=7 column 5; YZ slice at x=5 column 7.
        assert_eq!(
            pixel(xz, xz_w, 5, z),
            pixel(yz, yz_w, 7, z),
            "z={z}: XZ and YZ disagree"
        );
    }
    assert!(distinct.len() > 1, "a gradient row is not one colour");
    // A crosshair beyond the volume is clamped, not refused; omitted, it is the centre.
    let clamped = portable_orthogonal_slices(&session, Some([u32::MAX; 3])).unwrap();
    assert_eq!(
        clamped.crosshair_xyz,
        [shape[0] - 1, shape[1] - 1, shape[2] - 1]
    );
    let centred = portable_orthogonal_slices(&session, None).unwrap();
    assert_eq!(
        centred.crosshair_xyz,
        [shape[0] / 2, shape[1] / 2, shape[2] / 2]
    );
    let (pngs, _) = portable_orthogonal_slice_pngs(&session, Some([5, 7, 3])).unwrap();
    for png in &pngs {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
    assert_eq!(
        u32::from_be_bytes(pngs[0][16..20].try_into().unwrap()),
        shape[0],
        "XY PNG width"
    );
    assert_eq!(
        u32::from_be_bytes(pngs[1][20..24].try_into().unwrap()),
        shape[2],
        "XZ PNG height"
    );
}
#[test]
fn desktop_frame_budget_bounds_colour_and_optional_depth_payloads() {
    assert_eq!(desktop_frame_size(4096, 4096, 1).unwrap().width, 4096);
    assert!(desktop_frame_size(4097, 4096, 1).is_err());
    assert!(desktop_frame_size(4096, 4096, 3).is_err());
    assert!(desktop_frame_size(0, 1, 1).is_err());
    assert!(desktop_frame_size(u32::MAX, u32::MAX, u64::MAX).is_err());
}

#[test]
fn png_frame_result_owns_exact_binary_attachment() {
    let payload = BinaryFrameAttachments::png(2, 1, vec![137, 80, 78, 71]);

    assert_eq!(payload.codec, newvolim_protocol::FrameCodec::Png);
    assert_eq!((payload.width, payload.height), (2, 1));
    assert_eq!(payload.target.extent, PhysicalExtent::new(2, 1).unwrap());
    assert_eq!(payload.target.color_encoding, ColorEncoding::Srgb);
    assert_eq!(payload.target.depth, DepthAttachment::None);
    assert_eq!(payload.progress, FrameProgress::Final);
    assert_eq!(payload.color, vec![137, 80, 78, 71]);
    assert!(payload.ray_distance_pfm.is_none());
}

#[test]
fn paired_palace_attachment_is_serialized_as_depth_aware() {
    let color = palace_png::RgbaFrame::new(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
    let depth = palace_png::RayDistanceFrame::new(2, 1, vec![0.25, f32::INFINITY]).unwrap();
    let payload = BinaryFrameAttachments::palace_attachments(
        palace_png::FrameAttachments::new(color, Some(depth)).unwrap(),
    )
    .unwrap();

    assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
    assert!(payload.ray_distance_pfm.is_some());
}

#[test]
fn portable_frame_payload_preserves_its_paired_depth_sidecar() {
    let payload = BinaryFrameAttachments::portable_frame_attachments(
        palace_core::gpu::PortableFrameAttachments::new(
            2,
            1,
            vec![1, 2, 3, 255, 4, 5, 6, 255],
            vec![0.25, f32::INFINITY],
        )
        .unwrap(),
    )
    .unwrap();

    assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
    assert_eq!(
        payload.ray_distance_pfm.unwrap(),
        b"Pf\n2 1\n-1.0\n\0\0\x80>\0\0\x80\x7f"
    );
}

#[test]
fn cached_annotation_calibration_matches_ngff_projection() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let file = root.join("zarr.json");
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    metadata["attributes"]["multiscales"][0]["datasets"][0]["coordinateTransformations"] = serde_json::json!([
        {"type":"scale","scale":[1.,0.7,1.3,2.1]},
        {"type":"translation","translation":[0.,-5.,7.,-11.]}
    ]);
    std::fs::write(&file, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let controls = CameraControls::default();
    let (basis, spacing) = fitted_session_basis(&session, controls).unwrap();
    let fast = FittedAnnotationProjector {
        calibration: session.portable_level_transform(0).unwrap(),
        shape: session.summary().voxel_shape_xyz.unwrap(),
        basis,
        spacing_zyx: [spacing[2], spacing[1], spacing[0]],
        size: FrameSize::new(320, 240).unwrap(),
    };
    for i in 0..257 {
        let voxel = [
            1. + (i * 17 % 29) as f64,
            1. + (i * 13 % 29) as f64,
            1. + (i * 7 % 13) as f64,
        ];
        let world = fast.calibration.voxel_to_world(voxel);
        let old = session.physical_point_voxel_xyz_f64(world).unwrap();
        let expected = palace_frame::project_point_with_basis(
            basis,
            fast.size,
            [
                old[2] as f32 * spacing[2],
                old[1] as f32 * spacing[1],
                old[0] as f32 * spacing[0],
            ],
        );
        let actual = fast.projection(world);
        assert_eq!(actual.is_some(), expected.is_some());
        if let (Some(a), Some(b)) = (actual, expected) {
            assert!((a.pixel[0] - b.pixel[0]).abs() < 0.0001);
            assert!((a.pixel[1] - b.pixel[1]).abs() < 0.0001);
            assert!((a.ray_distance - b.ray_distance).abs() < 0.0001);
        }
    }
    let outside = fast.calibration.voxel_to_world([-1., 5., 5.]);
    assert!(fast.projection(outside).is_none());
    assert!(session.physical_point_voxel_xyz_f64(outside).is_err());
}

#[test]
fn native_annotation_pick_respects_the_renderer_depth_bound() {
    let visible = Annotation::new(
        newvolim_scene::AnnotationId(4),
        "visible",
        newvolim_scene::AnnotationGeometry::Point([1.0, 0.0, 0.0]),
        [255, 216, 72],
    )
    .unwrap();
    let occluded = Annotation::new(
        newvolim_scene::AnnotationId(2),
        "occluded",
        newvolim_scene::AnnotationGeometry::Point([3.0, 0.0, 0.0]),
        [255, 216, 72],
    )
    .unwrap();
    let ray = newvolim_render::PickRay::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap();
    assert_eq!(
        depth_aware_annotation_pick(&[visible.clone(), occluded], ray, 1.0).unwrap(),
        Some(AnnotationPickPayload {
            annotation_id: 4,
            distance: 1.0,
        })
    );
    assert_eq!(
        depth_aware_annotation_pick(&[visible], ray, 0.9).unwrap(),
        None
    );
}

#[test]
fn portable_fallback_composites_world_graphs_without_changing_depth() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let mut graph: newvolim_protocol::TraceGraphData = serde_json::from_value(serde_json::json!({
            "graphId":"fallback", "coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "showThroughVolume":true,
            "nodes":[{"id":"a","position":[8.,16.,8.]},{"id":"b","position":[24.,16.,8.]}],
            "edges":[{"id":"ab","source":"a","target":"b"}]
        })).unwrap();
    let item = |g| newvolim_scene::authoring::Annotation {
        semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(g)),
        ..Default::default()
    };
    session
        .set_authored_annotations(&[item(graph.clone())])
        .unwrap();
    assert!(
        session.annotations().is_empty(),
        "semantic graphs must not expand into per-path scene annotations"
    );
    assert_eq!(session.annotation_primitives().spans().len(), 1);
    assert!(session.world_graph_annotations().is_some());
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.,
    };
    let size = FrameSize::new(64, 48).unwrap();
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [0, 0],
        zoom: 1.,
    }
    .validate()
    .unwrap();
    // The optimized native path still omits graphs from its projected copy.
    assert!(
        palace_annotation_primitives(&session, &root, size, controls)
            .unwrap()
            .is_empty()
    );
    let frame = palace_core::gpu::PortableFrameAttachments::new(
        64,
        48,
        [0, 0, 0, 255].repeat(64 * 48),
        vec![0.001; 64 * 48],
    )
    .unwrap();
    let output = composite_palace_scene_annotations(&session, request, frame.clone()).unwrap();
    assert_ne!(
        output.rgba, frame.rgba,
        "portable fallback must draw its graph"
    );
    assert_eq!(output.first_opacity_distance, frame.first_opacity_distance);
    graph.show_through_volume = false;
    session.set_authored_annotations(&[item(graph)]).unwrap();
    let hidden = composite_palace_scene_annotations(&session, request, frame.clone()).unwrap();
    assert_eq!(
        hidden.rgba, frame.rgba,
        "embedded graph respects opaque foreground depth"
    );
    assert_eq!(hidden.first_opacity_distance, frame.first_opacity_distance);
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn fused_detection_overlays_precede_complete_graphs_with_one_final_frame() {
    use newvolim_render::overlay::{
        overlay_marker_set_with_volume_depth, MarkerPoint, MarkerSet, MaskVolume,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let points: Vec<_> = (0..=5000)
        .map(|i| {
            let t = i as f64 / 5000.;
            [8. + 16. * t, 16. + 3. * (t * 10.).sin(), 8.]
        })
        .collect();
    let graph:newvolim_protocol::TraceGraphData=serde_json::from_value(serde_json::json!({"graphId":"overlay-order","coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},"showThroughVolume":true,"nodes":[{"id":"a","position":points[0]},{"id":"b","position":points[5000]}],"edges":[{"id":"ab","source":"a","target":"b","points":points}]})).unwrap();
    session
        .set_authored_annotations(&[newvolim_scene::authoring::Annotation {
            semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(graph)),
            ..Default::default()
        }])
        .unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.,
    };
    let markers = MarkerSet {
        points: vec![MarkerPoint {
            position_zyx: [8., 16., 16.],
            radius_world: 3.,
            radius_pixels: 4.,
            rgba: [20, 50, 230, 255],
        }],
        masks: vec![MaskVolume {
            cache_id: 30,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [32, 32, 16],
            occupied_min_xyz: [0; 3],
            occupied_max_xyz: [32, 32, 16],
            voxel_size_xyz: [1.; 3],
            occupancy: vec![255; 2048].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [90, 220, 40, 140],
            shaded: true,
            surface_only: false,
            exclude_volume_boundary: false,
        }],
        ..Default::default()
    };
    let controls = overlay_camera_controls(request).unwrap();
    let camera = session_marker_camera(&session, controls).unwrap();
    let primitives = palace_annotation_primitives_for_route(
        &session,
        &root,
        FrameSize::new(64, 48).unwrap(),
        controls,
        false,
    )
    .unwrap();
    assert!(primitives.len() > 4096);
    let deferred = session.with_deferred_portable_annotations();
    let (base, _) =
        demand_driven_scene_camera_draw_with_rays_at_levels(&deferred, request, &[0]).unwrap();
    for hidden in [false, true] {
        let base = if hidden {
            empty_scene_frame(request).unwrap()
        } else {
            base.clone()
        };
        let mut expected = base.clone();
        overlay_marker_set_with_volume_depth(
            &mut expected.rgba,
            &expected.first_opacity_distance,
            64,
            48,
            &camera,
            &markers,
        )
        .unwrap();
        let expected = palace_core::gpu::PortableAnnotationCompositeInput::composite_sparse_cpu(
            expected,
            primitives.clone(),
            32_000_000,
        )
        .unwrap();
        let actual = if hidden {
            composite_scene_overlays(&session, request, base.clone(), &markers, true, false)
                .unwrap()
        } else {
            let (frame, route) =
                scene_route_frame_for_display_with_markers(&session, request, &markers).unwrap();
            assert!(frame.scene_overlay_revision.is_some());
            assert!(frame.annotation_revision.is_some());
            composite_scene_overlays(
                &session,
                request,
                frame,
                &markers,
                true,
                matches!(route, RouteRenderer::Demand),
            )
            .unwrap()
        };
        assert!(actual.scene_overlay_revision.is_some());
        assert!(actual.annotation_revision.is_some());
        assert_eq!(actual.first_opacity_distance, base.first_opacity_distance);
        let mismatch = actual
            .rgba
            .iter()
            .zip(&expected.rgba)
            .enumerate()
            .find(|(_, (a, b))| a.abs_diff(**b) > 1);
        assert!(mismatch.is_none(), "hidden={hidden}, mismatch={mismatch:?}");
        let repeat =
            composite_scene_overlays(&session, request, actual.clone(), &markers, true, false)
                .unwrap();
        assert_eq!(
            actual, repeat,
            "the GPU receipts must prevent duplicate overlays"
        );
    }
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn fused_annotation_outside_reference_image_remains_pickable() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.,
    };
    let controls = CameraControls::default();
    let (basis, spacing) = fitted_session_basis(&session, controls).unwrap();
    let size = FrameSize::new(64, 48).unwrap();
    let voxel = [-2., 16., 8.];
    let physical = session
        .portable_level_transform(0)
        .unwrap()
        .voxel_to_world(voxel);
    let projection = palace_frame::project_point_with_basis(
        basis,
        size,
        [
            voxel[2] as f32 * spacing[2],
            voxel[1] as f32 * spacing[1],
            voxel[0] as f32 * spacing[0],
        ],
    )
    .unwrap();
    let x = projection.pixel[0].round() as usize;
    let y = projection.pixel[1].round() as usize;
    assert!(x < 64 && y < 48);
    let index = y * 64 + x;
    let initial = scene_route_frame(&session, request).unwrap();
    let ray = initial.rays[index];
    let distance = (0..3)
        .map(|k| (physical[k] - ray.origin[k]) * ray.direction[k])
        .sum();
    let id = place_on_ray(
        &mut session,
        "outside-reference",
        ray.origin,
        ray.direction,
        distance,
    );
    let point = std::array::from_fn(|k| ray.origin[k] + ray.direction[k] * distance);
    assert!(
        session.physical_point_voxel_xyz_f64(point).is_err(),
        "the case must be outside image sampling bounds"
    );
    let frame = scene_route_frame(&session, request).unwrap();
    assert!(frame.attachments.annotation_revision.is_some());
    assert_eq!(
        &frame.attachments.rgba[index * 4..index * 4 + 4],
        &[255, 216, 72, 255]
    );
    assert_eq!(
        pick_in_route_frame(&frame, index, session.annotation_primitives())
            .unwrap()
            .unwrap()
            .annotation_id,
        id
    );
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn fused_world_graph_route_matches_deferred_composite_and_keeps_depth() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session
        .add_point_annotation("visible point", [16, 16, 8])
        .unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.,
    };
    let (fused, _) =
        demand_driven_scene_camera_draw_with_rays_at_levels(&session, request, &[0]).unwrap();
    let revision = session.portable_world_annotations().unwrap().cache_id();
    assert_eq!(fused.annotation_revision, Some(revision));
    let deferred = session.with_deferred_portable_annotations();
    let (base, _) =
        demand_driven_scene_camera_draw_with_rays_at_levels(&deferred, request, &[0]).unwrap();
    assert_eq!(base.annotation_revision, None);
    let expected = composite_palace_scene_annotations(&deferred, request, base.clone()).unwrap();
    assert_eq!(fused.rgba, expected.rgba);
    assert_eq!(fused.first_opacity_distance, base.first_opacity_distance);
    let repeated = composite_palace_scene_annotations(&session, request, fused.clone()).unwrap();
    assert_eq!(fused, repeated, "fused annotations must not be drawn twice");
}

#[test]
fn hidden_image_large_graph_updates_with_camera_without_changing_depth() {
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(32, 32, 16), (16, 16, 8)], [1, 16, 16, 16]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let layer = newvolim_scene::LayerId(session.layer_channels()[0].layer_id);
    session.set_layer_visible(layer, false).unwrap();
    let points: Vec<_> = (0..=5000)
        .map(|i| {
            let t = f64::from(i) / 5000.;
            [8. + 16. * t, 12. + 6. * (t * 10.).sin(), 5. + 5. * t]
        })
        .collect();
    let graph: newvolim_protocol::TraceGraphData = serde_json::from_value(serde_json::json!({
            "graphId":"large-hidden", "coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
            "nodes":[{"id":"a","position":points[0]},{"id":"b","position":points[5000]}],
            "edges":[{"id":"ab","source":"a","target":"b","points":points}]
        })).unwrap();
    session
        .set_authored_annotations(&[newvolim_scene::authoring::Annotation {
            semantic: Some(newvolim_protocol::AnnotationSemantic::Graph(graph)),
            ..Default::default()
        }])
        .unwrap();
    let mut request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.,
    };
    let primitives = palace_annotation_primitives_for_route(
        &session,
        &root,
        FrameSize::new(64, 48).unwrap(),
        CameraControls::default(),
        false,
    )
    .unwrap();
    assert!(primitives.len() > palace_core::gpu::PortableAnnotationCompositeInput::MAX_PRIMITIVES);
    let background = empty_scene_frame(request).unwrap();
    let first = composite_palace_scene_annotations(&session, request, background.clone()).unwrap();
    assert_ne!(first.rgba, background.rgba);
    assert_eq!(
        first.first_opacity_distance,
        background.first_opacity_distance
    );
    request.orbit_x = 90;
    let second = composite_palace_scene_annotations(&session, request, background.clone()).unwrap();
    assert_ne!(
        first.rgba, second.rgba,
        "graph-only frames must respond to orbit changes"
    );
    assert_eq!(
        second.first_opacity_distance,
        background.first_opacity_distance
    );
}

#[test]
fn fixture_annotations_project_to_the_portable_gpu_record_stream() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.add_point_annotation("centre", [16, 16, 4]).unwrap();
    let words = project_session_annotation_words(
        &session,
        &root,
        FrameSize::new(64, 48).unwrap(),
        CameraControls::default(),
    )
    .unwrap();
    assert_eq!(
        words.len(),
        newvolim_render::PortableAnnotationPrimitive::WORDS
    );
    assert_eq!(&words[..2], &[1, 1]);
    assert_eq!(words[2], 0x00ff_d848);
    assert!(f32::from_bits(words[6]).is_finite());
}

#[test]
fn a_close_camera_keeps_the_frame_when_an_annotation_is_behind_its_eye() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    let size = FrameSize::new(64, 48).unwrap();
    let controls = CameraControls {
        zoom: 4.0,
        ..CameraControls::default()
    };
    let projector = DesktopAnnotationProjector {
        session: &session,
        root: &root,
        size,
        controls,
    };
    let near = [16.64, 16.64, 1000.0];
    let far = session.voxel_point_physical_f64([64.0, 64.0, 0.5]).unwrap();
    assert!(
        projector.projection(near).is_none(),
        "the point is behind the camera"
    );
    assert!(projector.projection(far).is_some());
    session
        .add_point_annotation_physical("behind", near)
        .unwrap();
    session.add_point_annotation_physical("front", far).unwrap();
    let records = project_session_annotation_words(&session, &root, size, controls).unwrap();
    assert_eq!(
        records.len(),
        newvolim_render::PortableAnnotationPrimitive::WORDS
    );
}

#[test]
fn fitted_annotation_projection_matches_palace_file_projection() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.add_point_annotation("point", [16, 21, 4]).unwrap();
    let size = FrameSize::new(160, 120).unwrap();
    let extent = PhysicalExtent::new(size.width, size.height).unwrap();
    let shape = session.summary().voxel_shape_xyz.unwrap();
    let centre_voxel = shape.map(|extent| extent as f64 * 0.5);
    let centre = session.voxel_point_physical_f64(centre_voxel).unwrap();
    let projected_centre = DesktopAnnotationProjector {
        session: &session,
        root: &root,
        size,
        controls: CameraControls::default(),
    }
    .projection(centre)
    .unwrap();
    assert!((projected_centre.pixel[0] - 79.5).abs() < 1e-4);
    assert!((projected_centre.pixel[1] - 59.5).abs() < 1e-4);
    for controls in [
        CameraControls::default(),
        CameraControls {
            orbit_delta: [80, -30],
            zoom: 0.7,
            ..CameraControls::default()
        },
        CameraControls {
            focus_xyz: Some([0.2, 0.4, 0.6]),
            zoom: 2.0,
            ..CameraControls::default()
        },
    ] {
        let mut direct = Vec::new();
        let projector = DesktopAnnotationProjector {
            session: &session,
            root: &root,
            size,
            controls,
        };
        for span in session.annotation_primitives().spans() {
            project_annotation_primitive_span_into(
                session.annotation_primitives(),
                *span,
                extent,
                &projector,
                &mut direct,
            )
            .unwrap();
        }
        let fitted = project_session_annotation_records(&session, &root, size, controls).unwrap();
        assert_eq!(direct.len(), fitted.len());
        for (a, b) in direct.iter().zip(&fitted) {
            for (a, b) in a.vertices.iter().zip(&b.vertices) {
                assert!((a.pixel[0] - b.pixel[0]).abs() < 1e-4);
                assert!((a.pixel[1] - b.pixel[1]).abs() < 1e-4);
                assert!((a.ray_distance - b.ray_distance).abs() < 1e-4);
            }
        }
    }
}

/// The direct portable volume's rays are the fitted Palace ray reordered ZYX → XYZ **and**
/// taken from physical units into level-zero voxel units. The fixture's anisotropic
/// `0.29 × 0.26 × 0.26` spacing makes the two conversions distinguishable: an identity
/// mapping, or a scale applied on the wrong axis, changes the origin by a factor of four.
#[test]
fn fitted_palace_camera_rays_are_reordered_and_rescaled_for_the_portable_xyz_volume() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let size = FrameSize::new(3, 2).unwrap();
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [37, -19],
        zoom: 1.2,
    };
    let spacing = [0.26_f32, 0.26, 0.29];
    let palace = camera_ray_for_local_zarr(&root, size, controls, [0, 0]).unwrap();
    let rays = portable_camera_rays_xyz(&root, size, controls, [0, 0, 0], spacing).unwrap();
    assert_eq!(rays.len(), 6);
    assert_eq!(
        rays[0].origin_xyz,
        [
            palace.origin[2] / 0.26,
            palace.origin[1] / 0.26,
            palace.origin[0] / 0.29
        ]
    );
    let translated = portable_camera_rays_xyz(&root, size, controls, [5, 7, 2], spacing).unwrap();
    assert_eq!(
        translated[0].origin_xyz,
        [
            palace.origin[2] / 0.26 - 5.0,
            palace.origin[1] / 0.26 - 7.0,
            palace.origin[0] / 0.29 - 2.0,
        ]
    );
    assert_eq!(translated[0].direction_xyz, rays[0].direction_xyz);
    let raw = [
        palace.direction[2] / 0.26,
        palace.direction[1] / 0.26,
        palace.direction[0] / 0.29,
    ];
    let length = raw.iter().map(|value| value * value).sum::<f32>().sqrt();
    for axis in 0..3 {
        assert!((rays[0].direction_xyz[axis] - raw[axis] / length).abs() < 1e-6);
    }
    assert!(portable_camera_rays_xyz(&root, size, controls, [0, 0, 0], [0.0, 1.0, 1.0]).is_err());
}

/// The demand route's world ray is the physical Palace ray plus the layer translation —
/// nothing else. Applying the layer scale to an already-physical origin was the defect that
/// put the camera inside the fixture's box; a translation-only mapping under an anisotropic
/// scale distinguishes the two.
#[test]
fn demand_world_ray_adds_only_the_layer_translation_to_the_physical_palace_ray() {
    let transform =
        newvolim_scene::LayerTransform::new([0.5, 0.25, 2.0], [10.0, 20.0, 30.0]).unwrap();
    let ray = palace_frame::CameraRay {
        origin: [1.0, 2.0, 3.0],
        direction: [0.0, 0.6, 0.8],
    };
    let world = demand_world_ray_from_camera(ray, transform).unwrap();
    assert_eq!(world.origin(), [13.0, 22.0, 31.0]);
    assert_eq!(world.direction(), [0.8, 0.6, 0.0]);
    assert_eq!((world.near(), world.far()), (0.0, f32::MAX));
}

#[test]
fn fitted_native_camera_and_page_submission_adapt_to_palace_dvr() {
    let submission = newvolim_render::PortablePageSubmission::from_uploads([
        newvolim_render::PortablePageUpload {
            page: 0,
            words: vec![0, 1],
        },
    ])
    .unwrap();
    let frame = newvolim_render::NativePortableFrameInput::new(
        vec![newvolim_render::NativeLayerDescriptor {
            layer_id: newvolim_scene::LayerId(1),
            page_offset: 0,
            page_count: 1,
            transform: newvolim_scene::LayerTransform::IDENTITY,
        }],
        submission,
    )
    .unwrap();
    let volume = newvolim_render::NativePortableVolumeInput::new(
        frame,
        [2, 1, 1],
        newvolim_render::PortableScalarType::Uint16,
        newvolim_render::PortableChannelTransfer {
            color_srgb: [255, 0, 0],
            window_start: 0.0,
            window_end: 1.0,
            opacity: 1.0,
            inverted: false,
        },
    )
    .unwrap();
    let draw = newvolim_render::NativePortableDrawInput::new(
        volume,
        [1, 1],
        newvolim_render::PortableCameraControls::new([0, 0], 1.0).unwrap(),
        vec![],
    )
    .unwrap();
    let camera = newvolim_render::NativePortableCameraDrawInput::new(
        draw,
        vec![newvolim_render::PortableCameraRay {
            origin_xyz: [-1.0, 0.5, 0.5],
            direction_xyz: [1.0, 0.0, 0.0],
        }],
    )
    .unwrap();
    assert_eq!(
        palace_slice_words_from_admitted_volume(&camera.draw.volume, 2, 0).unwrap(),
        vec![0, 1]
    );
    let (level, rays) = palace_dvr_packet_from_native_camera(&camera).unwrap();
    let input = level.raymarch_input(1, 1, rays, 1.0).unwrap();
    let transfer = palace_transfer_from_native_camera(&camera).unwrap();
    assert_eq!(transfer.classify(0.0), [255, 0, 0, 0]);
    assert_eq!(transfer.classify(1.0), [255, 0, 0, 255]);
    // Voxel-centred box over the two voxels: x from -0.5 to 1.5. From x = -1 the ray enters
    // at 0.5 and samples every unit from there: x = -0.5 reads the transparent voxel 0, and
    // x = 0.5 — half a voxel before voxel 1's position at x = 1 — reads the opaque one.
    assert_eq!(
        input
            .render_cpu(&transfer, 1.0 / 256.0)
            .unwrap()
            .first_opacity_distance,
        [1.5]
    );
    let resident_chunk_camera =
        newvolim_render::NativePortableCameraDrawInput::new_with_voxel_origin(
            camera.draw.clone(),
            [7, 0, 0],
            camera.rays.clone(),
        )
        .unwrap();
    let (_, rays) = palace_dvr_packet_from_native_camera(&resident_chunk_camera).unwrap();
    assert_eq!(rays[0].point_at(0.0), Some([6.0, 0.5, 0.5]));
    let (level, rays) = palace_dvr_packet_from_native_camera(&resident_chunk_camera).unwrap();
    let input = level.raymarch_input(1, 1, rays, 1.0).unwrap();
    assert_eq!(
        input
            .render_cpu(&transfer, 1.0 / 256.0)
            .unwrap()
            .first_opacity_distance,
        [1.5]
    );
    let mut transformed = camera.clone();
    transformed.draw.volume.frame.descriptors[0].transform =
        newvolim_scene::LayerTransform::new([2.0, 1.0, 1.0], [0.0; 3]).unwrap();
    let (level, rays) = palace_dvr_packet_from_native_camera(&transformed).unwrap();
    let input = level.raymarch_input(1, 1, rays, 1.0).unwrap();
    // Scale 2 on x: voxels at x = 0 and 2, box from -1 to 3, entered from x = -2 after one
    // unit; unit samples at x = -1 and 0 read voxel 0, x = 1 reads the opaque voxel 1.
    assert_eq!(
        input
            .render_cpu(&transfer, 1.0 / 256.0)
            .unwrap()
            .first_opacity_distance,
        [3.0]
    );
}

#[test]
fn palace_slice_adapter_reads_an_admitted_four_page_channel_in_order() {
    let transfer = newvolim_render::PortableChannelTransfer {
        color_srgb: [255, 255, 255],
        window_start: 0.0,
        window_end: 1.0,
        opacity: 1.0,
        inverted: false,
    };
    let volume = newvolim_render::NativePortableVolumeInput {
        frame: newvolim_render::NativePortableFrameInput {
            descriptors: vec![],
            page_submission: newvolim_render::PortablePageSubmission {
                pages: [vec![0], vec![1], vec![2], vec![3]],
            },
        },
        dimensions_xyz: [2, 2, 1],
        scalar_type: newvolim_render::PortableScalarType::Uint16,
        channels: vec![newvolim_render::PortableVolumeChannel {
            page_offset: 0,
            page_count: 4,
            transfer,
        }],
    };

    assert_eq!(
        palace_slice_words_from_admitted_volume(&volume, 2, 0).unwrap(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        palace_slice_words_from_admitted_volume_with_local_wgpu(
            &LocalSession::default(),
            &volume,
            2,
            0
        )
        .unwrap(),
        vec![0, 1, 2, 3]
    );
    let payload = palace_slice_payload(&LocalSession::default(), &volume, 2, 0).unwrap();
    assert_eq!((payload.width, payload.height), (2, 2));
    assert!(payload.color.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
fn portable_ball_fixture_matches_palaces_linked_orthogonal_panes() {
    const EDGE: u32 = 32;
    let words = (0..EDGE)
        .flat_map(|z| {
            (0..EDGE).flat_map(move |y| {
                (0..EDGE).map(move |x| {
                    let centered =
                        [x, y, z].map(|coordinate| coordinate as f32 / EDGE as f32 - 0.5);
                    let distance = centered
                        .iter()
                        .map(|value| value * value)
                        .sum::<f32>()
                        .sqrt();
                    (10.0 * (0.5 - distance))
                        .clamp(0.0, 1.0)
                        .mul_add(65535.0, 0.0) as u32
                })
            })
        })
        .collect::<Vec<_>>();
    let volume = newvolim_render::NativePortableVolumeInput {
        frame: newvolim_render::NativePortableFrameInput {
            descriptors: vec![],
            page_submission: newvolim_render::PortablePageSubmission {
                pages: [words, vec![], vec![], vec![]],
            },
        },
        dimensions_xyz: [EDGE, EDGE, EDGE],
        scalar_type: newvolim_render::PortableScalarType::Uint16,
        channels: vec![newvolim_render::PortableVolumeChannel {
            page_offset: 0,
            page_count: 1,
            transfer: newvolim_render::PortableChannelTransfer {
                color_srgb: [255, 255, 255],
                window_start: 0.0,
                window_end: 65535.0,
                opacity: 1.0,
                inverted: false,
            },
        }],
    };
    let transfer = palace_core::gpu::PortableTransferFunction::new(
        0.0,
        65535.0,
        // Palace's `grey_ramp` slice fixture uses the ramp intensity for both RGB and
        // alpha, preserving transparent empty pixels without a separate compositing pass.
        (0..=255)
            .map(|value| [value, value, value, value])
            .collect(),
    )
    .unwrap();
    let portable = [0, 1, 2].map(|axis| {
        palace_slice_words_from_admitted_volume(&volume, axis, EDGE / 2)
            .unwrap()
            .into_iter()
            .flat_map(|word| transfer.classify(word as f32))
            .collect::<Vec<_>>()
    });
    let palace = palace_frame::render_synthetic_orthogonal_at_rgba(
        EDGE,
        FrameSize::new(EDGE, EDGE).unwrap(),
        [EDGE / 2; 3],
    )
    .unwrap();
    for (portable, palace) in portable.into_iter().zip(palace) {
        assert_eq!(portable.len(), palace.pixels().len());
        let errors = portable
            .iter()
            .copied()
            .zip(palace.pixels())
            .enumerate()
            .fold([0_u8; 4], |mut errors, (index, (left, right))| {
                errors[index % 4] = errors[index % 4].max(left.abs_diff(*right));
                errors
            });
        assert!(
            errors.iter().all(|&error| error <= 2),
            "portable/PALACE RGBA errors: {errors:?}; first portable {:?}, Palace {:?}",
            &portable[..4],
            &palace.pixels()[..4],
        );
    }

    let red_transfer = palace_core::gpu::PortableTransferFunction::new(
        0.0,
        65535.0,
        (0..=255).map(|value| [value, 0, 0, value]).collect(),
    )
    .unwrap();
    let portable = [0, 1, 2].map(|axis| {
        palace_slice_words_from_admitted_volume(&volume, axis, EDGE / 2)
            .unwrap()
            .into_iter()
            .flat_map(|word| red_transfer.classify(word as f32))
            .collect::<Vec<_>>()
    });
    let palace = palace_frame::render_synthetic_orthogonal_red_ramp_at_rgba(
        EDGE,
        FrameSize::new(EDGE, EDGE).unwrap(),
        [EDGE / 2; 3],
    )
    .unwrap();
    for (portable, palace) in portable.into_iter().zip(palace) {
        let maximum_error = portable
            .into_iter()
            .zip(palace.pixels())
            .map(|(left, right)| left.abs_diff(*right))
            .max()
            .unwrap();
        assert!(
            maximum_error <= 1,
            "portable/Palace red-ramp fixture differed by {maximum_error}"
        );
    }

    let mut anisotropic = volume.clone();
    anisotropic.frame.descriptors = vec![newvolim_render::NativeLayerDescriptor {
        layer_id: newvolim_scene::LayerId(1),
        page_offset: 0,
        page_count: 1,
        transform: newvolim_scene::LayerTransform::new([0.26, 0.26, 0.29], [0.0; 3]).unwrap(),
    }];
    let [xy, xz, yz] = palace_slice_aspect_ratios(&anisotropic);
    assert!((xy - 1.0).abs() < 1e-12);
    assert!((xz - (0.26 / 0.29)).abs() < 1e-12);
    assert!((yz - (0.26 / 0.29)).abs() < 1e-12);
}

#[test]
fn declared_channel_window_colour_and_opacity_map_to_the_portable_slice_lut() {
    let volume = newvolim_render::NativePortableVolumeInput {
        frame: newvolim_render::NativePortableFrameInput {
            descriptors: vec![],
            page_submission: newvolim_render::PortablePageSubmission {
                pages: [vec![10], vec![], vec![], vec![]],
            },
        },
        dimensions_xyz: [1, 1, 1],
        scalar_type: newvolim_render::PortableScalarType::Uint16,
        channels: vec![newvolim_render::PortableVolumeChannel {
            page_offset: 0,
            page_count: 1,
            transfer: newvolim_render::PortableChannelTransfer {
                color_srgb: [255, 32, 64],
                window_start: 10.0,
                window_end: 20.0,
                opacity: 0.5,
                inverted: false,
            },
        }],
    };
    let transfer = palace_transfer_from_native_volume(&volume).unwrap();
    assert_eq!(transfer.classify(10.0), [255, 32, 64, 0]);
    assert_eq!(transfer.classify(15.0), [255, 32, 64, 64]);
    assert_eq!(transfer.classify(20.0), [255, 32, 64, 127]);
}

#[test]
fn ordered_multi_channel_slice_composites_its_distinct_page_ranges() {
    let transfer = |color_srgb| newvolim_render::PortableChannelTransfer {
        color_srgb,
        window_start: 0.0,
        window_end: 1.0,
        opacity: 0.5,
        inverted: false,
    };
    let volume = newvolim_render::NativePortableVolumeInput {
        frame: newvolim_render::NativePortableFrameInput {
            descriptors: vec![],
            page_submission: newvolim_render::PortablePageSubmission {
                pages: [vec![1], vec![1], vec![], vec![]],
            },
        },
        dimensions_xyz: [1, 1, 1],
        scalar_type: newvolim_render::PortableScalarType::Uint16,
        channels: vec![
            newvolim_render::PortableVolumeChannel {
                page_offset: 0,
                page_count: 1,
                transfer: transfer([255, 0, 0]),
            },
            newvolim_render::PortableVolumeChannel {
                page_offset: 1,
                page_count: 1,
                transfer: transfer([0, 255, 0]),
            },
        ],
    };
    assert_eq!(
        palace_slice_words_from_channel_with_local_wgpu(&LocalSession::default(), &volume, 0, 2, 0)
            .unwrap(),
        vec![1]
    );
    assert_eq!(
        palace_slice_words_from_channel_with_local_wgpu(&LocalSession::default(), &volume, 1, 2, 0)
            .unwrap(),
        vec![1]
    );
    let linear = newvolim_render::composite_portable_scene_samples(&[(
        &[volume.channels[0].transfer, volume.channels[1].transfer],
        &[1.0, 1.0],
    )])
    .unwrap();
    assert_eq!(linear, [0.5, 0.5, 0.0, 1.0]);
    assert_eq!(
        portable_linear_premultiplied_to_srgb8(linear),
        [188, 188, 0, 255]
    );
    assert!(
        palace_slice_payload(&LocalSession::default(), &volume, 2, 0)
            .unwrap()
            .color
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
}

#[test]
fn co_registered_portable_scene_slice_composites_layers_in_declared_order() {
    let layer = |id, page, color_srgb| newvolim_render::PortableSceneLayerInput {
        layer_id: newvolim_scene::LayerId(id),
        transform: newvolim_scene::LayerTransform::IDENTITY,
        voxel_origin_xyz: [0; 3],
        dimensions_xyz: [1, 1, 1],
        scalar_type: newvolim_render::PortableScalarType::Uint16,
        channels: vec![newvolim_render::PortableVolumeChannel {
            page_offset: page,
            page_count: 1,
            transfer: newvolim_render::PortableChannelTransfer {
                color_srgb,
                window_start: 0.0,
                window_end: 1.0,
                opacity: 0.5,
                inverted: false,
            },
        }],
    };
    let scene = newvolim_render::NativePortableSceneInput {
        frame: newvolim_render::NativePortableFrameInput {
            descriptors: vec![],
            page_submission: newvolim_render::PortablePageSubmission {
                pages: [vec![1], vec![1], vec![], vec![]],
            },
        },
        layers: vec![layer(1, 0, [255, 0, 0]), layer(2, 1, [0, 255, 0])],
    };
    assert_eq!(
        palace_scene_slice_rgba(&scene, 2, 0).unwrap(),
        // The shared oracle is premultiplied `[0.25, 0.5, 0.0, 0.75]`; PNG stores its
        // RGB components straight, after un-premultiplication and sRGB encoding.
        (1, 1, vec![156, 213, 0, 191])
    );
    let mut transformed = scene.clone();
    transformed.layers[1].transform =
        newvolim_scene::LayerTransform::new([2.0, 1.0, 1.0], [0.0; 3]).unwrap();
    assert_eq!(
        palace_scene_slice_rgba(&transformed, 2, 0).unwrap(),
        (1, 1, vec![156, 213, 0, 191])
    );
    transformed.layers[1].transform =
        newvolim_scene::LayerTransform::new([1.0; 3], [2.0, 0.0, 0.0]).unwrap();
    assert_eq!(
        palace_scene_slice_rgba(&transformed, 2, 0).unwrap(),
        (1, 1, vec![255, 0, 0, 128])
    );
}

#[test]
fn transformed_portable_scene_slice_uses_floor_nearest_physical_sampling() {
    let layer = |id, page, color_srgb| newvolim_render::PortableSceneLayerInput {
        layer_id: newvolim_scene::LayerId(id),
        transform: newvolim_scene::LayerTransform::IDENTITY,
        voxel_origin_xyz: [0; 3],
        dimensions_xyz: [1, 1, 1],
        scalar_type: newvolim_render::PortableScalarType::Uint16,
        channels: vec![newvolim_render::PortableVolumeChannel {
            page_offset: page,
            page_count: 1,
            transfer: newvolim_render::PortableChannelTransfer {
                color_srgb,
                window_start: 0.0,
                window_end: 1.0,
                opacity: 0.5,
                inverted: false,
            },
        }],
    };
    let mut scene = newvolim_render::NativePortableSceneInput {
        frame: newvolim_render::NativePortableFrameInput {
            descriptors: vec![],
            // The second layer's first target voxel is green and its second is transparent.
            // At physical x=0.5 with target scale=0.6, floor(0.5 / 0.6) selects voxel 0;
            // a round-to-nearest implementation would incorrectly select voxel 1.
            page_submission: newvolim_render::PortablePageSubmission {
                pages: [vec![1], vec![1, 0], vec![], vec![]],
            },
        },
        layers: vec![layer(1, 0, [255, 0, 0]), layer(2, 1, [0, 255, 0])],
    };
    scene.layers[1].dimensions_xyz = [2, 1, 1];
    scene.layers[1].transform =
        newvolim_scene::LayerTransform::new([0.6, 1.0, 1.0], [0.0; 3]).unwrap();
    assert_eq!(
        palace_scene_slice_rgba(&scene, 2, 0).unwrap(),
        (1, 1, vec![156, 213, 0, 191])
    );

    // Translating the target's voxel-0 boundary onto the reference centre still selects its
    // first voxel. This fixes the convention at an exact transformed boundary.
    scene.layers[1].transform =
        newvolim_scene::LayerTransform::new([0.6, 1.0, 1.0], [0.5, 0.0, 0.0]).unwrap();
    assert_eq!(
        palace_scene_slice_rgba(&scene, 2, 0).unwrap(),
        (1, 1, vec![156, 213, 0, 191])
    );
}

/// The direct portable route's pick occludes behind, and admits in front of, the surface of
/// the frame the route displays for the same packet — read through the same
/// `direct_route_frame` the render command uses.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn native_portable_picker_uses_its_matching_camera_packet_and_depth() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let draw = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [2, 2, 0],
        extent_xyz: [1, 1, 1],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let packet = native_portable_camera_draw_for_session(draw, &session).unwrap();
    let physical_rays = direct_route_physical_rays(&session, &packet).unwrap();
    let frame = direct_route_frame(&session, &packet, &physical_rays).unwrap();
    let (index, origin, direction, near, surface, far) = roomiest_pixel(
        frame.rays.len(),
        |pixel| (frame.rays[pixel].origin, frame.rays[pixel].direction),
        |pixel| f64::from(frame.attachments.first_opacity_distance[pixel]),
    );
    let request = NativePortablePickRequest {
        draw,
        x: (index % 64) as u32,
        y: (index / 64) as u32,
    };

    let behind = place_on_ray(
        &mut session,
        "behind",
        origin,
        direction,
        surface + (far - surface) / 2.0,
    );
    assert_eq!(
        pick_native_portable_annotation_for_session(request, &session).unwrap(),
        None,
        "an annotation behind the first-opacity surface must be occluded"
    );
    let front_distance = near + (surface - near) / 2.0;
    let front = place_on_ray(&mut session, "front", origin, direction, front_distance);
    assert_ne!(front, behind);
    let hit = pick_native_portable_annotation_for_session(request, &session)
        .unwrap()
        .expect("an annotation in front of the first-opacity surface must be selectable");
    assert_eq!(hit.annotation_id, front);
    assert!((hit.distance - front_distance).abs() < 0.5);
}

/// The frame the direct route displays carries **physical** distances whichever renderer
/// produced it. On this fixture Palace's page DVR does not admit a fitted camera packet
/// ("raymarch input is not admitted"), so the route is the native recorder's — whose own
/// distances are the voxel-space ray parameter. The route frame must convert them per ray
/// by the same factor the picker uses, and the anisotropic fixture makes that factor
/// distinguishable from one.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn direct_route_frame_reports_physical_distances() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let draw = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [2, 2, 0],
        extent_xyz: [1, 1, 1],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let packet = native_portable_camera_draw_for_session(draw, &session).unwrap();
    let physical_rays = direct_route_physical_rays(&session, &packet).unwrap();
    let frame = direct_route_frame(&session, &packet, &physical_rays).unwrap();
    assert_eq!(frame.renderer, RouteRenderer::Native);
    let native = newvolim_wgpu_frame::render_portable_camera_draw(&packet, 0).unwrap();
    let mut converted = 0_usize;
    for (pixel, (shown, raw)) in frame
        .attachments
        .first_opacity_distance
        .iter()
        .zip(&native.ray_distances)
        .enumerate()
    {
        let factor = physical_rays[pixel].physical_distance_per_palace_unit;
        if raw.is_finite() {
            let expected = (f64::from(*raw) * factor) as f32;
            assert_eq!(
                *shown, expected,
                "pixel {pixel}: {raw} voxel units × {factor}"
            );
            converted += usize::from((factor - 1.0).abs() > 1e-3);
        } else {
            assert_eq!(*shown, *raw);
        }
    }
    assert!(
        converted > 0,
        "the anisotropic fixture must give a per-ray factor other than one somewhere"
    );
    // And the pick reads that same frame: identical depth at every pixel.
    let again = direct_route_frame(&session, &packet, &physical_rays).unwrap();
    assert_eq!(
        again.attachments.first_opacity_distance,
        frame.attachments.first_opacity_distance
    );
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn demand_driven_scene_admits_the_two_channel_fixture() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/two-channel-gradient.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0, 0, 0],
        extent_xyz: [1, 1, 1],
        width: 16,
        height: 12,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
    assert_eq!((frame.width, frame.height), (16, 12));
    assert!(frame.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0));
}

/// Level selection must actually drive the frame, not answer zero forever.
///
/// `select_portable_level` and the per-level geometry were implemented and tested separately;
/// what this covers is that the desktop route consults them, that the answer responds to the
/// camera in the right direction, and that a *coarse* level renders — which exercises a
/// different source array, transform and chunk grid than level zero.
#[test]
fn demand_scene_level_follows_the_camera_and_frame_extent() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let level = |width: u32, height: u32, zoom: f32| {
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom,
        }
        .validate()
        .unwrap();
        demand_scene_level(&session, FrameSize::new(width, height).unwrap(), controls).unwrap()
    };

    // More pixels over the same volume means a finer footprint, so a larger frame must never
    // choose a coarser level than a smaller one.
    let small = level(16, 12, 1.0);
    let large = level(256, 192, 1.0);
    assert!(
        large <= small,
        "a {large}-level 256x192 frame is coarser than a {small}-level 16x12 frame"
    );
    assert!(
        small > large,
        "this fixture must distinguish the two extents"
    );

    // Pulling the camera back enlarges the footprint, which may only coarsen the level. At
    // 16x12 every zoom already sits on the coarsest level (two microns per pixel against a
    // one-micron coarsest spacing), so the distance pair uses a frame where the fixture's
    // three levels are all reachable: 128x96 selects 0, 1 and 2 at zoom 0.5, 1 and 2.
    let near = level(128, 96, 0.5);
    let far = level(128, 96, 2.0);
    assert!(
        far >= near,
        "moving out chose a finer level: {far} after {near}"
    );
    assert!(
        far > near,
        "this fixture must distinguish the two distances"
    );

    // The fixture declares three levels and selection must reach beyond the finest.
    assert_eq!(session.portable_level_spacings().unwrap().len(), 3);
    assert!(far >= 1, "selection never left level zero");
}

/// A coarse level must render end to end: a different source array, a different physical
/// transform, and a different chunk grid than level zero all have to line up.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn demand_driven_scene_renders_a_coarse_level() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    // A small frame pulled back selects a coarse level for this fixture.
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0, 0, 0],
        extent_xyz: [1, 1, 1],
        width: 16,
        height: 12,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 2.0,
    };
    let size = desktop_frame_size(request.width, request.height, 1).unwrap();
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .unwrap();
    let chosen = demand_scene_level(&session, size, controls).unwrap();
    assert!(chosen > 0, "this fixture must select a coarse level here");

    let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
    assert_eq!((frame.width, frame.height), (16, 12));
    assert!(
        frame.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0),
        "the coarse-level frame must actually render volume"
    );
    // Renderer-owned depth still pairs with colour at a coarse level.
    for (pixel, distance) in frame
        .rgba
        .chunks_exact(4)
        .zip(&frame.first_opacity_distance)
    {
        if pixel[3] > 0 {
            assert!(distance.is_finite() && *distance > 0.0, "got {distance}");
        } else {
            assert_eq!(*distance, f32::INFINITY);
        }
    }
}

/// Palace's own Vulkan raycaster against the desktop's portable demand route, with everything
/// that is *not* the renderer matched: the same fitted camera, the same transfer table, no
/// shading, and level zero forced on both sides.
///
/// What still differs is the compositor itself, and each difference is known and measured
/// (report in `docs/audits/STAGE0.md`):
///
/// - **Hit set.** Identical: every ray that finds volume on one side finds it on the other.
/// - **Depth.** Both sample the nearest voxel of the same voxel-centred grid, but from
///   different entry faces: Palace's entry/exit pass rasterizes the corner box
///   `[0, dims × spacing]` and its sample *on* that face rounds to an index outside the
///   array and is skipped, so its first contribution is one step (`|dir ⊙ spacing|`) in;
///   the portable pass enters its voxel-centred box half a voxel later and samples half a
///   step (0.065) in. The difference is a constant per ray, `−0.076` on the fixture's centre
///   rays (it was `−0.224` before the desktop's box was voxel-centred), and never exceeds
///   one Palace step.
/// - **Colour.** Palace keeps its accumulated colour in 8 bits between steps and truncates
///   (`from_uniform` is `uint(v * 255)`), which loses small increments — most of all in the
///   weak channels, so the fixture's `[255, 51, 85]` transfer comes back with green and blue
///   proportionally low. The portable pass accumulates in `f32`, so its hue is the
///   transfer's exactly. Per-pixel alpha scatters by tens of levels either way from the
///   different sample positions through membrane-thin structure; in aggregate the two agree.
///
/// Run with `--nocapture` for the full report. The assertions are the bounds those
/// differences permit, set from the measured report.
#[test]
#[ignore = "comparison; requires a local WGPU adapter and Vulkan"]
fn compare_desktop_portable_and_server_renderers() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let size = FrameSize::new(64, 48).unwrap();
    let controls = CameraControls::default().validate().unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();

    // The demand route's transfer, rebuilt as Palace's table so both classify identically.
    let probe = session
        .local_layer_chunk_plan_for_chunks_at_level(
            LayerRenderLimits::new(4, 4),
            0,
            &[[0, 0, 0]],
            8,
        )
        .unwrap();
    let state = probe[0].request.layer.channels[0].state.clone();
    let portable_transfer = palace_transfer_from_channel_state(&state).unwrap();
    let entries = portable_transfer.entries().to_vec();
    let transfer = palace_frame::TransFuncOperator::r#gen(
        portable_transfer.min(),
        portable_transfer.max(),
        entries.len(),
        |index| palace_core::data::Vector::<palace_core::dim::D4, u8>::from(entries[index]),
    );

    let server = palace_frame::render_local_zarr_with_camera_attachments_using(
        &root,
        size,
        controls,
        palace_frame::CameraRenderOptions {
            shading: palace_frame::Shading::None,
            transfer,
            lod_coarseness: 0.0,
            ..Default::default()
        },
    )
    .unwrap();
    let server_colour = server.color().pixels().to_vec();
    let server_depth = server.ray_distance().unwrap();

    let portable = render_demand_driven_scene_camera_draw_at_level(
        &session,
        NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 64,
            height: 48,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        },
        0,
    )
    .unwrap();

    assert_eq!(server_colour.len(), portable.rgba.len());
    let pixels = portable.first_opacity_distance.len();
    let mut colour_differs = 0_usize;
    let mut max_channel = 0_i32;
    let mut sum_channel = 0_i64;
    let mut server_hits = 0_usize;
    let mut portable_hits = 0_usize;
    let mut both = 0_usize;
    let mut only_one = 0_usize;
    let mut depth_delta_sum = 0.0_f64;
    let mut depth_delta_max = 0.0_f32;
    let mut signed_depth_sum = 0.0_f64;
    let mut within_a_voxel = 0_usize;
    for pixel in 0..pixels {
        let a = &portable.rgba[pixel * 4..pixel * 4 + 4];
        let b = &server_colour[pixel * 4..pixel * 4 + 4];
        if a != b {
            colour_differs += 1;
        }
        for channel in 0..4 {
            let delta = (i32::from(a[channel]) - i32::from(b[channel])).abs();
            max_channel = max_channel.max(delta);
            sum_channel += i64::from(delta);
        }
        let pd = portable.first_opacity_distance[pixel];
        let sd = server_depth.distances()[pixel];
        server_hits += usize::from(sd.is_finite());
        portable_hits += usize::from(pd.is_finite());
        match (sd.is_finite(), pd.is_finite()) {
            (true, true) => {
                both += 1;
                let delta = (pd - sd).abs();
                depth_delta_sum += f64::from(delta);
                depth_delta_max = depth_delta_max.max(delta);
                signed_depth_sum += f64::from(pd - sd);
                within_a_voxel += usize::from(delta <= 0.29);
            }
            (false, false) => {}
            _ => only_one += 1,
        }
    }
    let mean_depth_delta = if both == 0 {
        0.0
    } else {
        depth_delta_sum / both as f64
    };
    let mean_signed = if both == 0 {
        0.0
    } else {
        signed_depth_sum / both as f64
    };
    println!("pixels: {pixels}");
    println!(
        "colour: {colour_differs} differing ({:.1}%), max channel delta {max_channel}, mean \
             channel delta {:.2}",
        100.0 * colour_differs as f64 / pixels as f64,
        sum_channel as f64 / (pixels * 4) as f64
    );
    println!(
        "finite depth: server {server_hits}, portable {portable_hits}, both {both}, only one \
             side {only_one}; where both: mean |delta| {mean_depth_delta:.4}, max {depth_delta_max:.4}, \
             mean signed (portable - server) {mean_signed:+.4}, within one z voxel (0.29) \
             {within_a_voxel}"
    );
    println!(
        "transfer: window [{}, {}], colour {:?}, opacity {}, {} entries, entry 128 = {:?}",
        portable_transfer.min(),
        portable_transfer.max(),
        state.color_srgb,
        state.opacity,
        entries.len(),
        entries[128]
    );
    let hits = (0..pixels)
        .filter(|pixel| server_depth.distances()[*pixel].is_finite())
        .collect::<Vec<_>>();
    let mean_alpha = |colour: &[u8]| {
        hits.iter()
            .map(|pixel| f64::from(colour[pixel * 4 + 3]))
            .sum::<f64>()
            / hits.len() as f64
    };
    let mut alpha_delta = hits
        .iter()
        .map(|pixel| {
            i32::from(portable.rgba[pixel * 4 + 3]) - i32::from(server_colour[pixel * 4 + 3])
        })
        .collect::<Vec<_>>();
    alpha_delta.sort_unstable();
    println!(
        "alpha over {} hit pixels: mean server {:.1}, mean portable {:.1}; portable - server \
             percentiles 5/25/50/75/95: {} {} {} {} {}",
        hits.len(),
        mean_alpha(&server_colour),
        mean_alpha(&portable.rgba),
        alpha_delta[hits.len() / 20],
        alpha_delta[hits.len() / 4],
        alpha_delta[hits.len() / 2],
        alpha_delta[3 * hits.len() / 4],
        alpha_delta[19 * hits.len() / 20]
    );
    for &pixel in hits.iter().step_by(hits.len() / 8).take(8) {
        println!(
            "  pixel {pixel}: server {:?} d={} | portable {:?} d={}",
            &server_colour[pixel * 4..pixel * 4 + 4],
            server_depth.distances()[pixel],
            &portable.rgba[pixel * 4..pixel * 4 + 4],
            portable.first_opacity_distance[pixel]
        );
    }

    // The same camera over the same box must find volume on the same rays: a pixel that is
    // finite on one side only can be a boundary voxel caught by one sampling grid and not the
    // other, never a systematic set.
    assert!(server_hits > 0 && portable_hits > 0);
    assert!(
        only_one * 20 <= both,
        "{only_one} pixels have a first-opacity surface on one side only against {both} shared"
    );
    // Depth: Palace's skipped face sample puts its first contribution one step (at most the
    // largest spacing, 0.29) further in than the portable pass's half-step start; nothing
    // else moves the surface, so every shared depth agrees within that step, and the signed
    // offset is bounded by it too.
    assert!(
        within_a_voxel == both,
        "only {within_a_voxel} of {both} shared depths agree within one voxel"
    );
    assert!(
        mean_signed.abs() <= 0.29,
        "depth differs systematically by {mean_signed:+.4} (portable - server)"
    );
    // Colour: the same transfer over the same rays must accumulate the same opacity in
    // aggregate. This is what caught the Vulkan raycaster compositing exactly one sample per
    // ray (mean alpha 19 against 208); after that fix the means are 202 and 208.
    let server_alpha = mean_alpha(&server_colour);
    let portable_alpha = mean_alpha(&portable.rgba);
    assert!(
        (server_alpha - portable_alpha).abs() <= 0.1 * portable_alpha,
        "mean alpha over hit pixels: server {server_alpha:.1}, portable {portable_alpha:.1}"
    );
    // The portable pass accumulates in f32, so its hue is the transfer's own at every pixel
    // with measurable colour.
    for &pixel in &hits {
        let colour = &portable.rgba[pixel * 4..pixel * 4 + 4];
        if colour[0] >= 64 {
            let expected_g = f64::from(colour[0]) * f64::from(state.color_srgb[1]) / 255.0;
            assert!(
                (f64::from(colour[1]) - expected_g).abs() <= 2.0,
                "pixel {pixel}: portable colour {colour:?} is not the transfer's hue"
            );
        }
    }
    // Palace keeps its state in 8 bits between steps, so its hue can only follow the
    // transfer if each conversion *rounds*: truncation dropped the weak channels' small
    // increments every step and the fixture's green came back a third low (28 for a red of
    // 206, against 41). Rounding is unbiased, so the error is a few levels of scatter per
    // pixel and nothing on average.
    let mut hue_error_sum = 0.0_f64;
    let mut hue_error_max = 0.0_f64;
    let mut hue_pixels = 0_usize;
    for &pixel in &hits {
        let colour = &server_colour[pixel * 4..pixel * 4 + 4];
        if colour[0] >= 64 {
            let expected_g = f64::from(colour[0]) * f64::from(state.color_srgb[1]) / 255.0;
            let error = f64::from(colour[1]) - expected_g;
            hue_error_max = hue_error_max.max(error.abs());
            hue_error_sum += error;
            hue_pixels += 1;
        }
    }
    assert!(hue_pixels > 0);
    let hue_bias = hue_error_sum / hue_pixels as f64;
    println!(
        "Palace hue over {hue_pixels} bright pixels: green bias {hue_bias:+.2} levels, worst \
             {hue_error_max:.1}"
    );
    assert!(
        hue_bias.abs() <= 1.0,
        "Palace's green is biased by {hue_bias:+.2} levels against the transfer's hue"
    );
    assert!(
        hue_error_max <= 12.0,
        "a pixel's green is {hue_error_max} levels off"
    );
}

/// Side-by-side portable-versus-native rendering of the **same packet**, reported rather than
/// asserted.
///
/// Rendering one packet both ways isolates the two things that actually differ in the
/// compositor — the blend rule and the first-opacity rule — from residency and level choice,
/// which are properties of the demand route rather than of the renderer. Findings are recorded
/// in `docs/audits/STAGE0.md`; run with `--nocapture`.
#[test]
#[ignore = "comparison report; requires a local WGPU adapter"]
fn compare_portable_and_native_scene_rendering() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0, 0, 0],
        extent_xyz: [2, 2, 2],
        width: 64,
        height: 48,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let packet = native_portable_scene_camera_draw_for_session(request, &session).unwrap();
    assert!(
        packet.draw.annotation_words.is_empty(),
        "compare volume rendering only"
    );
    let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
    let palace = render_palace_portable_scene_camera_draw(&session, &scene).unwrap();
    let native = newvolim_wgpu_frame::render_portable_scene_camera_draw(&packet, 0).unwrap();

    assert_eq!(
        palace.first_opacity_distance.len(),
        native.ray_distances.len()
    );
    let pixels = native.ray_distances.len();
    let mut colour_differs = 0_usize;
    let mut max_channel = 0_i32;
    let mut sum_channel = 0_i64;
    let mut palace_opaque = 0_usize;
    let mut native_opaque = 0_usize;
    let mut depth_differs = 0_usize;
    let mut max_depth = 0.0_f32;
    let mut palace_hits = 0_usize;
    let mut native_hits = 0_usize;
    for pixel in 0..pixels {
        let a = &palace.rgba[pixel * 4..pixel * 4 + 4];
        let b = native.rgba[pixel];
        if a != b {
            colour_differs += 1;
        }
        for channel in 0..4 {
            let delta = i32::from(a[channel]) - i32::from(b[channel]);
            max_channel = max_channel.max(delta.abs());
            sum_channel += i64::from(delta.abs());
        }
        if a[3] == 255 {
            palace_opaque += 1;
        }
        if b[3] == 255 {
            native_opaque += 1;
        }
        let pd = palace.first_opacity_distance[pixel];
        let nd = native.ray_distances[pixel];
        if pd.is_finite() {
            palace_hits += 1;
        }
        if nd.is_finite() {
            native_hits += 1;
        }
        if pd.is_finite() && nd.is_finite() {
            let delta = (pd - nd).abs();
            if delta > 1e-4 {
                depth_differs += 1;
            }
            max_depth = max_depth.max(delta);
        } else if pd.is_finite() != nd.is_finite() {
            depth_differs += 1;
        }
    }
    println!("pixels: {pixels}");
    println!(
        "colour: {colour_differs} differing pixels ({:.1}%), max channel delta {max_channel}, \
             mean channel delta {:.2}",
        100.0 * colour_differs as f64 / pixels as f64,
        sum_channel as f64 / (pixels * 4) as f64
    );
    println!("fully opaque pixels: palace {palace_opaque}, native {native_opaque}");
    println!(
        "depth: {depth_differs} differing pixels, max finite delta {max_depth}; \
             finite-depth pixels palace {palace_hits}, native {native_hits}"
    );
    println!("step size: {}", scene.step_size());
    for pixel in [0_usize, pixels / 4, pixels / 2, pixels / 2 + 7, pixels - 1] {
        println!(
            "  pixel {pixel}: palace {:?} d={} | native {:?} d={}",
            &palace.rgba[pixel * 4..pixel * 4 + 4],
            palace.first_opacity_distance[pixel],
            native.rgba[pixel],
            native.ray_distances[pixel]
        );
    }
}

/// Cost of building a frame's native ray table. Run in **release** with `--nocapture`.
#[test]
#[ignore = "measurement, not an assertion"]
fn measure_native_camera_ray_table_cost() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let controls = CameraControls::default().validate().unwrap();
    for (width, height) in [(64_u32, 48_u32), (256, 192)] {
        let size = FrameSize::new(width, height).unwrap();
        let start = std::time::Instant::now();
        let rays =
            portable_camera_rays_xyz(&root, size, controls, [0, 0, 0], [0.26, 0.26, 0.29]).unwrap();
        println!(
            "{width}x{height}: {:?} for {} rays",
            start.elapsed(),
            rays.len()
        );
    }
}

/// Interactive cost of the demand route, reported rather than asserted.
///
/// Run with `--nocapture`. The numbers are recorded in `docs/audits/STAGE0.md`; this exists so the claim
/// "the portable route is interactive" can be checked rather than assumed, and so a regression
/// has something to be compared against. It asserts only that a frame completes, because a
/// timing threshold on a shared machine would be a flaky test rather than evidence.
#[test]
#[ignore = "measurement, not an assertion; requires a local WGPU adapter"]
fn measure_demand_driven_scene_frame_cost() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    for (width, height) in [(64_u32, 48_u32), (256, 192)] {
        let request = NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        };
        let size = desktop_frame_size(width, height, 1).unwrap();
        let controls = CameraControls {
            focus_xyz: None,
            orientation: None,
            orbit_delta: [0, 0],
            zoom: 1.0,
        }
        .validate()
        .unwrap();
        let level = demand_scene_level(&session, size, controls).unwrap();

        // Breakdown probe: how much of a frame is camera-ray construction?
        {
            let transform = session.portable_level_transform(level).unwrap();
            let probe = session
                .local_layer_chunk_plan_for_chunks_at_level(
                    LayerRenderLimits::new(4, 4),
                    level,
                    &[[0, 0, 0]],
                    8,
                )
                .unwrap();
            let source = &probe[0].request.source;
            let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
            let dimensions: [u32; 3] =
                std::array::from_fn(|axis| source.shape[spatial[axis]] as u32);
            let (minimum, maximum) = layer_world_box(transform, [0; 3], dimensions);
            let start = std::time::Instant::now();
            let rays =
                portable_demand_world_rays(dimensions, size, controls, transform, minimum, maximum)
                    .unwrap();
            println!("  rays only: {:?} for {} rays", start.elapsed(), rays.len());
        }
        let cold = std::time::Instant::now();
        let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
        let cold = cold.elapsed();
        assert!(frame.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0));

        let mut warm = Vec::new();
        for orbit in 1..=5 {
            let request = NativePortableDrawRequest {
                orbit_x: orbit,
                ..request
            };
            let start = std::time::Instant::now();
            render_demand_driven_scene_camera_draw(&session, request).unwrap();
            warm.push(start.elapsed());
        }
        let total: std::time::Duration = warm.iter().sum();
        let mean = total / warm.len() as u32;
        println!(
            "{width}x{height} level {level}: cold {cold:?}, warm mean {mean:?} over {} frames \
                 (min {:?}, max {:?})",
            warm.len(),
            warm.iter().min().unwrap(),
            warm.iter().max().unwrap()
        );
    }
}

/// The device cache, proven by counting acquisitions rather than by timing.
///
/// The device is owned by the **session**, not by a process-wide static. A static is never
/// dropped, which leaves the graphics driver's background threads alive at `exit()`; on this
/// host that faulted in the driver's `[vkps] Update` thread on roughly a third of runs, and a
/// minimal probe confirmed the cause — dropping a device before exit crashed 0/20 times,
/// leaking one crashed 8/20. Session ownership keeps the sharing that matters, every pass of
/// one frame, while guaranteeing the device is destroyed before the process tears down.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn portable_routes_share_one_wgpu_device_per_session() {
    use crate::session::PORTABLE_DEVICE_ACQUISITIONS;
    use std::sync::atomic::Ordering;

    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session.add_point_annotation("centre", [16, 16, 4]).unwrap();

    let before = PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed);
    let first = session.portable_device();
    assert!(first.is_some(), "this host has an eligible WGPU adapter");
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        1,
        "the first use must acquire exactly once"
    );
    for _ in 0..8 {
        assert!(std::ptr::eq(
            first.unwrap(),
            session.portable_device().unwrap()
        ));
    }
    let recorder = session.portable_recorder().unwrap();
    for _ in 0..8 {
        assert!(std::ptr::eq(recorder, session.portable_recorder().unwrap(),));
    }
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        1
    );

    // A converging demand frame re-renders several times and then composites annotations,
    // exercising several routes; none of them may acquire again.
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0, 0, 0],
        extent_xyz: [1, 1, 1],
        width: 24,
        height: 18,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let frame = render_demand_driven_scene_camera_draw(&session, request).unwrap();
    let composited = composite_palace_scene_annotations(&session, request, frame).unwrap();
    assert_eq!(composited.width, 24);
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        1,
        "a converging demand frame plus an annotation composite must reuse the one device"
    );

    // A clone shares the same device, so handing the session to a render path costs nothing.
    let shared = session.clone();
    assert!(std::ptr::eq(
        first.unwrap(),
        shared.portable_device().unwrap()
    ));
    assert!(std::ptr::eq(recorder, shared.portable_recorder().unwrap(),));
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        1
    );

    // A genuinely separate session acquires its own, which is the scope that makes teardown
    // deterministic.
    let other = LocalSession::default();
    assert!(other.portable_device().is_some());
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        2
    );

    // A server-owned context deliberately crosses otherwise independent dataset sessions.
    // It is still dropped normally with the application, unlike the unsafe leaked static
    // which motivated session ownership originally.
    let context = crate::session::PortableRendererContext::default();
    let first_dataset =
        LocalSession::with_dataset_pixels_and_renderer(Default::default(), context.clone());
    let second_dataset =
        LocalSession::with_dataset_pixels_and_renderer(Default::default(), context);
    let process_recorder = first_dataset.portable_recorder().unwrap();
    assert!(std::ptr::eq(
        process_recorder,
        second_dataset.portable_recorder().unwrap(),
    ));
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        3,
        "two independent datasets in one server context acquire only once"
    );
}

/// The milestone claim, tested directly: chunk demand comes from the renderer, so the
/// webview-supplied chunk region no longer influences what is rendered. Two requests with
/// deliberately different regions must produce byte-identical frames, and the frame must
/// actually contain volume — an all-transparent frame would pass trivially.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn demand_driven_scene_ignores_the_webview_chunk_region() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let camera = |origin_xyz, extent_xyz| NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz,
        extent_xyz,
        width: 24,
        height: 18,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let first =
        render_demand_driven_scene_camera_draw(&session, camera([0, 0, 0], [1, 1, 1])).unwrap();
    let second =
        render_demand_driven_scene_camera_draw(&session, camera([3, 2, 1], [1, 1, 1])).unwrap();
    assert_eq!(
        first, second,
        "the webview chunk region must no longer decide what is rendered"
    );
    let wider =
        render_demand_driven_scene_camera_draw(&session, camera([0, 0, 0], [4, 4, 4])).unwrap();
    assert_eq!(first, wider);

    assert_eq!(first.width, 24);
    assert_eq!(first.height, 18);
    assert!(
        first.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0),
        "the demand-driven frame must actually render volume"
    );
    // Renderer-owned depth still pairs with that colour: an opacified pixel carries a finite
    // physical distance, and a transparent one stays at positive infinity.
    for (pixel, distance) in first
        .rgba
        .chunks_exact(4)
        .zip(&first.first_opacity_distance)
    {
        if pixel[3] > 0 {
            assert!(distance.is_finite() && *distance > 0.0, "got {distance}");
        } else {
            assert_eq!(*distance, f32::INFINITY);
        }
    }
}

/// Palace owns both passes of an ordered scene frame.  This covers the desktop wiring of the
/// second one: the session's projected annotations reach Palace as admitted primitives, the
/// composite paints over the raymarched colour, the local adapter agrees with the core
/// oracle exactly, and the volume's first-opacity attachment survives untouched — the picker
/// depends on that last property.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn palace_scene_annotation_composite_paints_over_its_own_frame_and_keeps_volume_depth() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session.add_point_annotation("centre", [16, 16, 4]).unwrap();
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0, 0, 0],
        extent_xyz: [1, 1, 1],
        width: 32,
        height: 24,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 1.0,
    };
    let size = desktop_frame_size(request.width, request.height, 1).unwrap();
    let controls = CameraControls {
        focus_xyz: None,
        orientation: None,
        orbit_delta: [request.orbit_x, request.orbit_y],
        zoom: request.zoom,
    }
    .validate()
    .unwrap();

    // The session's own annotations must be admissible as Palace primitives.
    let projected = palace_annotation_primitives(&session, &root, size, controls).unwrap();
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0].annotation_id(), 1);

    let packet = native_portable_scene_camera_draw_for_session(request, &session).unwrap();
    let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
    let frame = render_palace_portable_scene_camera_draw(&session, &scene).unwrap();
    let hit = frame
        .first_opacity_distance
        .iter()
        .position(|distance| distance.is_finite() && *distance > 0.0)
        .expect("the admitted fixture camera must opacify at least one pixel");

    // A primitive at distance zero over that pixel is unconditionally in front of the
    // volume, so the composite must paint it whatever the fixture's depths happen to be.
    let painted = palace_core::gpu::ProjectedAnnotationPrimitive::point(
        1,
        [255, 0, 255],
        0.5,
        [
            (hit % frame.width as usize) as f32,
            (hit / frame.width as usize) as f32,
            0.0,
        ],
    )
    .unwrap();
    let input = palace_core::gpu::PortableAnnotationCompositeInput::new(
        frame.clone(),
        vec![painted, projected[0]],
    )
    .unwrap();
    let expected = input.composite_cpu().unwrap();
    assert_eq!(
        &expected.rgba[hit * 4..hit * 4 + 4],
        &[255, 0, 255, 255],
        "the composite must paint an annotation in front of the first-opacity surface"
    );
    assert_eq!(
        expected.first_opacity_distance, frame.first_opacity_distance,
        "the composite must leave the volume first-opacity attachment untouched"
    );
    let composited = palace_annotation_composite_on_adapter(&session, &input)
        .expect("this host has an eligible WGPU adapter");
    assert_eq!(composited, expected);

    // The desktop wiring itself renders and composites without falling back.
    let payload = render_native_portable_scene_camera_draw_for_session(request, &session).unwrap();
    assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
}

/// Pins the routing the loose picker smoke cannot: the occluding distance a scene annotation
/// pick is tested against must be Palace's own ordered-scene attachment, bit for bit, and it
/// must be volume-only.  With that real depth in hand the fixture then proves the intended
/// behaviour directly — an annotation in front of the first-opacity surface is selectable and
/// one behind it is not.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn portable_scene_pick_depth_is_palace_volume_depth_and_occludes_behind_annotations() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let packet = native_portable_scene_camera_draw_for_session(
        NativePortableDrawRequest {
            focus_xyz: None,
            orientation: None,
            origin_xyz: [0, 0, 0],
            extent_xyz: [1, 1, 1],
            width: 32,
            height: 24,
            orbit_x: 0,
            orbit_y: 0,
            zoom: 1.0,
        },
        &session,
    )
    .unwrap();
    let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
    let palace = palace_portable_scene_camera_draw_on_adapter(&session, &scene)
        .expect("this host has an eligible WGPU adapter");

    // A framed camera must contain both kinds of pixel, so the degenerate transparent-ray
    // admission is genuinely exercised here rather than only in the core fixtures.
    let hit = palace
        .first_opacity_distance
        .iter()
        .position(|distance| distance.is_finite() && *distance > 0.0)
        .expect("the admitted fixture camera must opacify at least one pixel");
    let miss = palace
        .first_opacity_distance
        .iter()
        .position(|distance| *distance == f32::INFINITY)
        .expect("the admitted fixture camera must have at least one ray miss the scene");

    // Routing: a hit pixel, a missed pixel and both frame edges resolve to the Palace word.
    // Each call re-renders the frame, so this samples rather than sweeping all of them.
    for index in [hit, miss, 0, palace.first_opacity_distance.len() - 1] {
        assert_eq!(
            portable_scene_pick_depth(&session, &packet, index).unwrap(),
            f64::from(palace.first_opacity_distance[index]),
            "pick depth at pixel {index} did not come from the Palace scene attachment"
        );
    }

    // Behaviour: straddle the first-opacity surface of a pixel that actually hit the volume.
    let index = hit;
    let depth = portable_scene_pick_depth(&session, &packet, index).unwrap();
    assert!(depth.is_finite() && depth > 0.0);
    let ray = packet.rays[index];
    let at = |factor: f64| -> [f64; 3] {
        std::array::from_fn(|axis| {
            f64::from(ray.origin_world[axis])
                + f64::from(ray.direction_world[axis]) * depth * factor
        })
    };
    let front = Annotation::new(
        newvolim_scene::AnnotationId(7),
        "front",
        newvolim_scene::AnnotationGeometry::Point(at(0.5)),
        [255, 216, 72],
    )
    .unwrap();
    let behind = Annotation::new(
        newvolim_scene::AnnotationId(9),
        "behind",
        newvolim_scene::AnnotationGeometry::Point(at(1.5)),
        [255, 216, 72],
    )
    .unwrap();
    let pick_ray = newvolim_render::PickRay::new(ray.origin_world, ray.direction_world).unwrap();
    let hit = depth_aware_annotation_pick(&[front.clone(), behind.clone()], pick_ray, depth)
        .unwrap()
        .expect("an annotation in front of the first-opacity surface must be selectable");
    assert_eq!(hit.annotation_id, 7);
    assert_eq!(
        depth_aware_annotation_pick(&[behind], pick_ray, depth).unwrap(),
        None,
        "an annotation behind the Palace first-opacity surface must stay occluded"
    );
}

/// The ordered-scene pick occludes behind, and admits in front of, the surface of the frame
/// the scene route displays — the demand-driven frame, read through the same
/// `scene_route_frame` the render command uses.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn native_portable_scene_picker_uses_ordered_scene_renderer_depth() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    // 128x96 at zoom 0.5 selects level zero on the corrected camera; at the coarsest level
    // every ray's first sample contributes, leaving no room in front of the surface.
    let draw = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [2, 2, 0],
        extent_xyz: [1, 1, 1],
        width: 128,
        height: 96,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 0.5,
    };
    let frame = scene_route_frame(&session, draw).unwrap();
    assert_eq!(frame.renderer, RouteRenderer::Demand);
    let (index, origin, direction, near, surface, far) = roomiest_pixel(
        frame.rays.len(),
        |pixel| (frame.rays[pixel].origin, frame.rays[pixel].direction),
        |pixel| f64::from(frame.attachments.first_opacity_distance[pixel]),
    );
    let request = NativePortableScenePickRequest {
        draw,
        x: (index % 128) as u32,
        y: (index / 128) as u32,
    };

    let behind = place_on_ray(
        &mut session,
        "behind",
        origin,
        direction,
        surface + (far - surface) / 2.0,
    );
    assert_eq!(
        pick_native_portable_scene_annotation_for_session(request, &session).unwrap(),
        None,
        "an annotation behind the first-opacity surface must be occluded"
    );
    let front_distance = near + (surface - near) / 2.0;
    let front = place_on_ray(&mut session, "front", origin, direction, front_distance);
    assert_ne!(front, behind);
    let hit = pick_native_portable_scene_annotation_for_session(request, &session)
        .unwrap()
        .expect("an annotation in front of the first-opacity surface must be selectable");
    assert_eq!(hit.annotation_id, front);
    assert!((hit.distance - front_distance).abs() < 0.5);
}

/// The scene display is the demand-driven frame over the whole level; the region-bounded
/// static packet the picker used to read has no volume outside its chunk. On a ray where
/// the displayed frame finds volume and the one-chunk packet finds none, an annotation
/// behind the displayed surface must be occluded — the old pick would have found it.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn scene_pick_is_occluded_by_the_displayed_demand_frame_not_the_region_packet() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    // 128x96 at zoom 0.5 selects level zero on the corrected camera; at the coarsest level
    // every ray's first sample contributes, leaving no room in front of the surface.
    let draw = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [2, 2, 0],
        extent_xyz: [1, 1, 1],
        width: 128,
        height: 96,
        orbit_x: 0,
        orbit_y: 0,
        zoom: 0.5,
    };
    let displayed = scene_route_frame(&session, draw).unwrap();
    assert_eq!(displayed.renderer, RouteRenderer::Demand);
    let packet = native_portable_scene_camera_draw_for_session(draw, &session).unwrap();
    let scene = palace_dvr_scene_from_native_camera(&packet).unwrap();
    let region_only = palace_portable_scene_camera_draw_on_adapter(&session, &scene)
        .expect("this host has an eligible WGPU adapter");

    let mut best: Option<(usize, f64, f64, f64, f64)> = None;
    for pixel in 0..displayed.rays.len() {
        let shown = f64::from(displayed.attachments.first_opacity_distance[pixel]);
        if !shown.is_finite() || region_only.first_opacity_distance[pixel].is_finite() {
            continue;
        }
        let ray = displayed.rays[pixel];
        let Some((near, far)) = fixture_box_crossing(ray.origin, ray.direction) else {
            continue;
        };
        let room = (shown - near).min(far - shown);
        if best.is_none_or(|(_, _, _, _, current)| room > current) {
            best = Some((pixel, near, shown, far, room));
        }
    }
    let (index, near, shown, far, room) =
        best.expect("the displayed frame must find volume the one-chunk packet does not");
    assert!(
        room >= 0.02,
        "no such ray has 0.02 um of room (best {room})"
    );
    let ray = displayed.rays[index];
    let request = NativePortableScenePickRequest {
        draw,
        x: (index % 128) as u32,
        y: (index / 128) as u32,
    };
    let behind = place_on_ray(
        &mut session,
        "behind",
        ray.origin,
        ray.direction,
        shown + (far - shown) / 2.0,
    );
    assert_eq!(
        pick_native_portable_scene_annotation_for_session(request, &session).unwrap(),
        None,
        "occluded by the displayed surface at {shown}; the region packet saw no volume here"
    );
    let front_distance = near + (shown - near) / 2.0;
    let front = place_on_ray(
        &mut session,
        "front",
        ray.origin,
        ray.direction,
        front_distance,
    );
    assert_ne!(front, behind);
    let hit = pick_native_portable_scene_annotation_for_session(request, &session)
        .unwrap()
        .expect("visible in front of the displayed surface");
    assert_eq!(hit.annotation_id, front);
}

/// The scene render command, fed the request shape the webview builds, returns the payload
/// the webview's validator accepts (final, sRGB RGBA8, paired `rayDistanceF32` PFM of the
/// frame's extent), and its depth is the route frame's — the surface the pick command reads.
#[test]
#[ignore = "requires a local WGPU adapter"]
fn scene_render_command_payload_is_the_webview_contract_over_the_route_frame() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session
        .add_point_annotation("marker", [64, 64, 16])
        .unwrap();
    // What `newvolimNativePortableDrawRequest` produces: a chunk region (irrelevant to the
    // demand-driven frame) plus the canvas extent and camera.
    let request = NativePortableDrawRequest {
        focus_xyz: None,
        orientation: None,
        origin_xyz: [1, 1, 1],
        extent_xyz: [2, 2, 2],
        width: 96,
        height: 64,
        orbit_x: 5,
        orbit_y: -3,
        zoom: 1.1,
    };
    let payload = render_native_portable_scene_camera_draw_for_session(request, &session).unwrap();
    assert_eq!(
        (payload.codec, payload.width, payload.height),
        (newvolim_protocol::FrameCodec::Png, 96, 64)
    );
    assert_eq!(payload.progress, FrameProgress::Final);
    assert_eq!(payload.target.depth, DepthAttachment::RayDistanceF32);
    assert_eq!(payload.target.color_format, ColorFormat::Rgba8Unorm);
    assert_eq!(payload.target.color_encoding, ColorEncoding::Srgb);
    assert!(payload.color.starts_with(b"\x89PNG\r\n\x1a\n"));
    let pfm = payload
        .ray_distance_pfm
        .expect("scene payload carries the PFM");
    // PFM as `palace_png` writes it: header, then rows bottom-to-top, little-endian f32.
    let header = b"Pf\n96 64\n-1.0\n";
    assert!(pfm.starts_with(header));
    let body = &pfm[header.len()..];
    assert_eq!(body.len(), 96 * 64 * 4);
    let mut distances = body
        .chunks_exact(4)
        .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect::<Vec<_>>()
        .chunks_exact(96)
        .rev()
        .flat_map(|row| row.to_vec())
        .collect::<Vec<_>>();
    let frame = scene_route_frame(&session, request).unwrap();
    assert_eq!(frame.renderer, RouteRenderer::Demand);
    assert_eq!(
        distances.len(),
        frame.attachments.first_opacity_distance.len()
    );
    assert_eq!(distances, frame.attachments.first_opacity_distance);
    assert!(distances.iter().any(|distance| distance.is_finite()));
    distances.clear();
}

mod render_invariants;
#[cfg(test)]
use render_invariants::support::fixture_box_crossing;
#[cfg(test)]
use render_invariants::support::place_on_ray;
#[cfg(test)]
use render_invariants::support::roomiest_pixel;

/// Same real sources, camera, selected LOD, sample step and WGPU shader; only ray
/// input representation changes. Runs separately from the live native-route test.
#[test]
#[ignore = "release measurement on local Ahlgren sources and hardware adapter"]
fn measure_real_ahlgren_compact_camera() {
    let root = Path::new("/husky/otherdataset/teresa/ahlgren/stitched");
    let mut session = LocalSession::default();
    session
        .open_local_omezarr(&root.join("ahlgren_5a_tissue_v5_hard_up.ome.zarr"))
        .unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let moving = session
        .add_portable_image_layer_with_identity(
            &root.join("ahlgren_6a_tissue_v5_hard_down.ome.zarr"),
            "ds_4c18446c00f9abacc329fa388a5d2f63699cc50233b8f07a6203e7b4db4dc792".into(),
            "ray-comparison-v1".into(),
        )
        .unwrap();
    session
        .set_image_layer_placement(
            moving,
            newvolim_scene::RigidPlacement::new(
                [0., 0., -0.8064275542547348, 0.5913329009438991],
                [-309.30277739561905, 31741.077181999823, 3265.586763139591],
            )
            .unwrap(),
        )
        .unwrap();
    let request = NativePortableDrawRequest {
        width: 1640,
        height: 1034,
        orbit_x: 30,
        orbit_y: 15,
        zoom: 1.,
        focus_xyz: None,
        orientation: None,
        origin_xyz: [0; 3],
        extent_xyz: [1; 3],
    };
    let mut reference: Option<palace_core::gpu::PortableFrameAttachments> = None;
    let previous = std::env::var_os("ROZT_EXPLICIT_SCENE_RAYS");
    for (trial, explicit) in [true, false, true, false, true, false]
        .into_iter()
        .enumerate()
    {
        if explicit {
            std::env::set_var("ROZT_EXPLICIT_SCENE_RAYS", "1");
        } else {
            std::env::remove_var("ROZT_EXPLICIT_SCENE_RAYS");
        }
        let started = std::time::Instant::now();
        let (input, table, _, levels) = full_level_scene_inputs_fitting(&session, request).unwrap();
        let prepare_ms = started.elapsed().as_secs_f64() * 1000.;
        let packet = input.to_gpu_input_without_page_words().unwrap();
        let ray_words = packet.rays.len();
        if !explicit {
            assert_eq!(ray_words, 32);
        }
        let started = std::time::Instant::now();
        let (frame, _, misses) = palace_demand_scene_on_adapter(&session, &input, &table).unwrap();
        let render_ms = started.elapsed().as_secs_f64() * 1000.;
        assert!(misses.iter().all(|word| *word == u32::MAX));
        let mut changed = 0;
        let mut maximum = 0;
        let mut sum = 0_u64;
        if let Some(reference) = &reference {
            for (a, b) in frame
                .rgba
                .chunks_exact(4)
                .zip(reference.rgba.chunks_exact(4))
            {
                let differences: [u8; 4] = std::array::from_fn(|axis| a[axis].abs_diff(b[axis]));
                changed += usize::from(differences.iter().any(|d| *d > 0));
                maximum = maximum.max(*differences.iter().max().unwrap());
                sum += differences.iter().map(|d| u64::from(*d)).sum::<u64>();
            }
            assert!(
                (changed as f64) / (1640. * 1034.) < 0.001,
                "ray input changed too many scientific pixels: {changed}"
            );
        } else {
            reference = Some(frame);
        }
        println!("CAMERA_MEASURE trial={trial} explicit={explicit} levels={levels:?} prepare_ms={prepare_ms:.3} render_ms={render_ms:.3} ray_words={ray_words} changed_pixels={changed} max_rgba_delta={maximum} sum_abs_delta={sum}");
    }
    if let Some(previous) = previous {
        std::env::set_var("ROZT_EXPLICIT_SCENE_RAYS", previous);
    } else {
        std::env::remove_var("ROZT_EXPLICIT_SCENE_RAYS");
    }
}

/// The on-top overlay is projected with the frame's own camera (the annotations' fit), at ray
/// distance zero so the compositor draws it over the volume, and clipped where it passes behind
/// the camera.
#[test]
fn top_overlay_projects_with_the_frame_camera_on_top_of_the_volume() {
    use crate::render::overlays::{project_authoring_points, project_session_annotation_words, TOP_OVERLAY_ANNOTATION_ID};
    let dir = tempfile::tempdir().unwrap();
    let root = chunked_two_level_store(dir.path(), [(64, 48, 32), (32, 24, 16)], [1, 16, 32, 32]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    assert!(!session.has_projected_overlays());
    let segment = newvolim_protocol::TopOverlaySegment {
        a: [10.0, 12.0, 8.0],
        b: [50.0, 30.0, 20.0],
        rgba: [255, 0, 0, 255],
        width: 4.0,
        end_radius: 3.0,
    };
    session.set_top_overlay(Some(newvolim_protocol::TopOverlay { revision: 1, segments: vec![segment], reference_width: 0 }));
    assert!(session.has_projected_overlays());
    let size = palace_frame::FrameSize::new(320, 240).unwrap();
    for orientation in [[0.0, 0.0, 0.0, 1.0], [0.2, -0.3, 0.1, 0.927]] {
        let norm = (orientation.iter().map(|v: &f32| v * v).sum::<f32>()).sqrt();
        let controls = palace_frame::CameraControls {
            orbit_delta: [0, 0],
            zoom: 1.3,
            orientation: Some(orientation.map(|v| v / norm)),
            focus_xyz: Some([0.5, 0.5, 0.5]),
        }
        .validate()
        .unwrap();
        let words = project_session_annotation_words(&session, &root, size, controls).unwrap();
        // Segment, then its two end dots.
        assert_eq!(words.len(), 3 * 13);
        assert_eq!(words[0], 2);
        assert_eq!(words[1], TOP_OVERLAY_ANNOTATION_ID);
        assert_eq!(f32::from_bits(words[3]), 2.0, "radius is half the width");
        let expected = project_authoring_points(&session, size, controls, &[segment.a, segment.b]).unwrap();
        for (k, base) in [(0, 4), (1, 7)] {
            let e = expected[k].unwrap();
            assert!((f32::from_bits(words[base]) as f64 - e[0]).abs() < 1e-3);
            assert!((f32::from_bits(words[base + 1]) as f64 - e[1]).abs() < 1e-3);
            assert_eq!(f32::from_bits(words[base + 2]), 0.0, "on top: zero ray distance");
        }
        assert_eq!(words[13], 1);
        assert_eq!(words[26], 1);
    }
    // A segment reaching behind the camera keeps its visible part.
    let controls = palace_frame::CameraControls { orbit_delta: [0, 0], zoom: 1.0, orientation: None, focus_xyz: None }
        .validate()
        .unwrap();
    let words_far = project_session_annotation_words(&session, &root, size, controls).unwrap();
    assert!(!words_far.is_empty());
    session.set_top_overlay(Some(newvolim_protocol::TopOverlay {
        revision: 2,
        segments: vec![newvolim_protocol::TopOverlaySegment { a: [32.0, 24.0, 16.0], b: [32.0, 24.0, -1.0e9], ..segment }],
        reference_width: 0,
    }));
    let words = project_session_annotation_words(&session, &root, size, controls).unwrap();
    assert!(words.len() >= 13 && words[0] == 2);
    assert!((0..6).all(|i| f32::from_bits(words[4 + i]).is_finite()));
    // Widths refer to a 640-pixel-wide view: this 320-pixel frame draws them at half width.
    session.set_top_overlay(Some(newvolim_protocol::TopOverlay { revision: 3, segments: vec![segment], reference_width: 640 }));
    let words = project_session_annotation_words(&session, &root, size, controls).unwrap();
    assert_eq!(f32::from_bits(words[3]), 1.0);
    session.set_top_overlay(None);
    assert!(!session.has_projected_overlays());
}
