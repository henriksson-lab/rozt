// rust-refactor: test-only
use std::{
    fs,
    path::Path,
    sync::{atomic::Ordering, Arc},
};

use newvolim_render::{LayerRenderLimits, PortableScalarType};
use newvolim_scene::authoring::{Annotation as QuPathAnnotation, Geometry as QuPathGeometry};
use newvolim_scene::{
    Annotation, AnnotationGeometry, AnnotationId, ChannelState, ChannelWindow, LayerId,
};

use super::*;
use super::{
    annotations::MAX_ANNOTATION_VERTICES,
    chunks::{
        assemble_portable_xyz_tiles, linear_chunk_index, portable_native_bytes_xyz, portable_words,
        portable_words_xyz,
    },
    open::VIRTUAL_SPATIAL_AXIS,
};

fn test_annotation_owner(annotation_id: u64) -> newvolim_protocol::ImageAnnotationOwner {
    newvolim_protocol::ImageAnnotationOwner {
        instance_id: "primary".into(),
        image_layer_id: 0,
        dataset_id: "fixture".into(),
        source_revision: "r1".into(),
        annotation_layer_id: 1,
        annotation_id,
    }
}

#[test]
fn prepared_graph_binding_shares_all_revision_geometry_and_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("graph.zarr");
    write_placement_test_store(&root, 1, 1, [1., 2., 3.]);
    let mut prepared = LocalSession::default();
    prepared.open_local_omezarr(&root).unwrap();
    let graph = Annotation::new(
        AnnotationId(91),
        "vessel",
        AnnotationGeometry::Polyline(vec![[1., 2., 1.], [5., 4., 2.]]),
        [20, 220, 240],
    )
    .unwrap();
    prepared
        .set_instance_annotation_display(
            vec![(graph, false, Some(false), test_annotation_owner(91))],
            InstanceAnnotationPrimitives::default(),
        )
        .unwrap();
    let packet = prepared.world_graph_annotations().unwrap();
    assert_eq!(packet.primitive_count, 1);
    let portable = prepared.portable_world_annotations().unwrap();
    assert_eq!(portable.primitive_count(), 1);
    assert_eq!(&portable.words()[4..], &packet.words[4..]);

    let mut frame = LocalSession::default();
    frame.open_local_omezarr(&root).unwrap();
    frame.install_prepared_annotation_binding(&prepared);
    assert!(Arc::ptr_eq(
        frame.portable_world_annotations().unwrap().words(),
        portable.words()
    ));
    assert_eq!(
        frame.portable_world_annotations().unwrap().cache_id(),
        portable.cache_id()
    );

    assert_eq!(
        frame.annotation_scene.scene.shared_annotations(),
        prepared.annotation_scene.scene.shared_annotations()
    );
    assert!(Arc::ptr_eq(
        &frame.annotation_scene.overlays,
        &prepared.annotation_scene.overlays
    ));
    assert!(Arc::ptr_eq(
        &frame.annotation_scene.graph_volume_modes,
        &prepared.annotation_scene.graph_volume_modes
    ));
    assert!(Arc::ptr_eq(
        &frame.annotation_scene.source_ids,
        &prepared.annotation_scene.source_ids
    ));
    assert!(Arc::ptr_eq(
        &frame.annotation_scene.instance_owners,
        &prepared.annotation_scene.instance_owners
    ));
    assert!(Arc::ptr_eq(
        &frame.world_graph_annotations().unwrap().words,
        &packet.words
    ));
    assert_eq!(
        frame.world_graph_annotations().unwrap().cache_id,
        packet.cache_id
    );
}

#[test]
fn placed_graph_batch_retains_source_owner_and_cached_geometry() {
    use newvolim_render::{AnnotationPrimitiveBatchBuilder, OverlayStyle};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("graph.zarr");
    write_placement_test_store(&root, 1, 1, [1., 2., 3.]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    // A placed secondary graph may extend beyond the primary image. It must not
    // invalidate the entire native packet through a primary-array bounds check.
    let geometry = AnnotationGeometry::Polyline(vec![[-5., 2., 1.], [5., 4., 2.]]);
    let id = AnnotationId(0);
    let mut batch = AnnotationPrimitiveBatchBuilder::default();
    batch
        .append_source(
            id,
            [&geometry],
            [20, 220, 240],
            1.,
            false,
            true,
            OverlayStyle::new(1., 0.25).unwrap(),
        )
        .unwrap();
    let batch = batch.finish();
    assert!(InstanceAnnotationPrimitives::new(batch.clone(), Default::default()).is_err());
    let primitives =
        InstanceAnnotationPrimitives::new(batch, [(id, test_annotation_owner(91))].into()).unwrap();
    session
        .set_instance_annotation_display(vec![], primitives)
        .unwrap();
    assert_eq!(session.source_annotation_id(id), Some(91));
    assert_eq!(session.graph_volume_mode(id), Some(false));
    assert_eq!(
        session.authored_annotation_primitives().primitives().len(),
        1
    );
    let native = session
        .world_graph_annotations()
        .expect("outside-primary graphs remain renderable");
    assert_eq!(native.primitive_count, 1);
    assert!(!session.has_projected_annotation_fallback());
    let packet = session.portable_world_annotations().unwrap();
    assert_eq!(packet.primitive_count(), 1);
    assert_eq!(&native.words[..3], &packet.words()[..3]);
    assert_eq!(&native.words[4..], &packet.words()[4..]);
    let mut frame = LocalSession::default();
    frame.open_local_omezarr(&root).unwrap();
    frame.install_prepared_annotation_binding(&session);
    assert!(Arc::ptr_eq(
        frame.portable_world_annotations().unwrap().words(),
        packet.words()
    ));
    frame
        .set_instance_annotation_display(vec![], InstanceAnnotationPrimitives::default())
        .unwrap();
    assert!(frame.authored_annotation_primitives().spans().is_empty());
    assert!(frame.source_annotation_id(id).is_none());
}

#[test]
#[ignore = "requires a local WGPU adapter"]
fn portable_renderer_context_is_shared_across_independent_sessions() {
    let before = PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed);
    let context = PortableRendererContext::default();
    let first =
        LocalSession::with_dataset_pixels_and_renderer(DatasetPixels::default(), context.clone());
    let second = LocalSession::with_dataset_pixels_and_renderer(DatasetPixels::default(), context);
    let recorder = first.portable_recorder().unwrap();
    recorder.prepare_frame_pipelines();
    assert!(std::ptr::eq(recorder, second.portable_recorder().unwrap()));
    assert_eq!(
        PORTABLE_DEVICE_ACQUISITIONS.load(Ordering::Relaxed) - before,
        1
    );
}

#[test]
fn palace_native_capability_admits_coregistered_scalar_channels() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("two-channel.zarr");
    write_placement_test_store(&root, 2, 1, [1., 2., 3.]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();

    let selected = session.palace_native_scalar_channels().unwrap();
    assert_eq!(selected.len(), 2);
    assert_eq!(selected[0].source_index, 0);
    assert_eq!(selected[1].source_index, 1);
    assert!(session.palace_native_scalar_channel().is_none());

    // Label display is supplied to the 3-D route as a selected mask volume and composited
    // against Palace's paired depth attachment. A sidebar label layer therefore must not
    // evict an otherwise exact scalar scene from the native base-volume path.
    session
        .annotation_scene
        .scene
        .insert_layer(newvolim_scene::Layer::labels(
            LayerId(7),
            "segmentation",
            newvolim_scene::LayerTransform::IDENTITY,
            newvolim_scene::LabelPalette::default(),
        ))
        .unwrap();
    assert_eq!(session.palace_native_scalar_channels().unwrap().len(), 2);

    let mut first = session
        .annotation_scene
        .scene
        .layer(LayerId(0))
        .unwrap()
        .channels[0]
        .clone();
    first.enabled = false;
    session.set_channel_state(LayerId(0), 0, first).unwrap();
    let selected = session.palace_native_scalar_channel().unwrap();
    assert_eq!(selected.source_index, 1);
    assert_eq!(selected.channel_axis, Some(0));
    assert_eq!(selected.time_axis, None);
    assert_eq!(selected.spatial_axes_xyz, [3, 2, 1]);

    let mut second = selected.channel.clone();
    second.volume_mode = newvolim_scene::ChannelVolumeMode::Isosurface;
    session.set_channel_state(LayerId(0), 1, second).unwrap();
    assert_eq!(
        session
            .palace_native_scalar_channel()
            .unwrap()
            .channel
            .volume_mode,
        newvolim_scene::ChannelVolumeMode::Isosurface
    );

    let mut second = selected.channel;
    second.volume_mode = newvolim_scene::ChannelVolumeMode::Volume;
    session.set_channel_state(LayerId(0), 1, second).unwrap();
    session
        .set_image_layer_placement(
            LayerId(0),
            newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [1., 0., 0.]).unwrap(),
        )
        .unwrap();
    let placed = session.palace_native_scalar_channel().unwrap();
    assert_eq!(placed.placement.translation_xyz, [1., 0., 0.]);

    session
        .set_image_layer_placement(LayerId(0), newvolim_scene::RigidPlacement::IDENTITY)
        .unwrap();
    let aligned = temp.path().join("aligned.zarr");
    write_placement_test_store(&aligned, 1, 1, [1., 2., 3.]);
    let aligned_id = session
        .add_portable_image_layer_with_identity(&aligned, "aligned".into(), "aligned-r1".into())
        .unwrap();
    let aligned_sources = session.palace_native_scalar_channels().unwrap();
    assert_eq!(aligned_sources.len(), 2);
    assert_eq!(aligned_sources[0].root, root.canonicalize().unwrap());
    assert_eq!(aligned_sources[1].root, aligned.canonicalize().unwrap());
    session
        .set_image_layer_placement(
            aligned_id,
            newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [1., 0., 0.]).unwrap(),
        )
        .unwrap();
    let placed_sources = session.palace_native_scalar_channels().unwrap();
    assert_eq!(placed_sources.len(), 2);
    assert_eq!(placed_sources[1].placement.translation_xyz, [1., 0., 0.]);
    session.set_layer_visible(aligned_id, false).unwrap();
    let moving = temp.path().join("moving.zarr");
    write_placement_test_store_with_translation(&moving, 1, 1, [1., 2., 3.], [5., 6., 7.]);
    let moving_id = session
        .add_portable_image_layer_with_identity(&moving, "moving".into(), "moving-r1".into())
        .unwrap();
    session.set_layer_visible(LayerId(0), false).unwrap();
    let secondary = session.palace_native_scalar_channel().unwrap();
    assert_eq!(secondary.root, moving.canonicalize().unwrap());
    assert_eq!(secondary.placement.translation_xyz, [5., 6., 7.]);
    session
        .set_image_layer_placement(
            moving_id,
            newvolim_scene::RigidPlacement::new([0., 0., 0., 1.], [10., 0., 0.]).unwrap(),
        )
        .unwrap();
    assert_eq!(
        session
            .palace_native_scalar_channel()
            .unwrap()
            .placement
            .translation_xyz,
        [15., 6., 7.]
    );
}

#[test]
fn palace_native_capability_admits_ome_05_tczyx_channels() {
    let root = std::path::Path::new(
        "/husky/otherdataset/teresa/ahlgren/human/omezarr/\
BLAZE_pancreas_disc_alignment/Consecutive discs/h2760_5a_inspp_c00.ome.zarr",
    );
    if !root.is_dir() {
        return;
    }
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let layer = session.annotation_scene.scene.layers().first().unwrap();
    let source = session.layer_scene.sources.get(&layer.id).unwrap();
    assert!(
        session.palace_native_scalar_channels().is_some(),
        "OME 0.5 source axes={:?}, channel={:?}, time={:?}, spatial={:?}, channels={}",
        source.axes,
        source.channel_axis,
        source.time_axis,
        source.spatial_axes_xyz,
        layer.channels.len(),
    );
}

#[test]
fn palace_native_capability_carries_time_and_channel_axis_selection() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"c","type":"channel"},{"name":"z","type":"space"},{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,2,1,1]}]}]}],"omero":{"channels":[{"active":false,"window":{"start":0,"end":100,"min":0,"max":65535}},{"active":true,"window":{"start":10,"end":200,"min":0,"max":65535}}]}}}"#,
        )
        .unwrap();
    fs::create_dir(root.path().join("0")).unwrap();
    fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[3,2,4,8,8],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,4,8,8]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}}"#,
        )
        .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session.set_timepoint(2).unwrap();
    let selected = session.palace_native_scalar_channel().unwrap();
    assert_eq!(selected.timepoint, 2);
    assert_eq!(selected.source_index, 1);
    assert_eq!(selected.time_axis, Some(0));
    assert_eq!(selected.channel_axis, Some(1));
    assert_eq!(selected.spatial_axes_xyz, [4, 3, 2]);
}

#[test]
fn native_capability_admits_different_spacing_but_preserves_level_and_unit_contracts() {
    let temp = tempfile::tempdir().unwrap();
    let reference = temp.path().join("reference.zarr");
    let moving = temp.path().join("moving.zarr");
    let fewer = temp.path().join("fewer.zarr");
    let mm = temp.path().join("mm.zarr");
    write_placement_test_store(&reference, 1, 2, [1., 2., 3.]);
    write_placement_test_store(&moving, 1, 2, [0.8, 1.5, 4.]);
    write_placement_test_store(&fewer, 1, 1, [1., 2., 3.]);
    write_placement_test_store(&mm, 1, 2, [0.001, 0.002, 0.003]);
    let path = mm.join("zarr.json");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("micrometer", "millimeter"),
    )
    .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(&reference).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let moving_id = session
        .add_portable_image_layer_with_identity(&moving, "moving".into(), "r1".into())
        .unwrap();
    assert_eq!(session.palace_native_scalar_channels().unwrap().len(), 2);
    session.set_layer_visible(moving_id, false).unwrap();
    let fewer_id = session
        .add_portable_image_layer_with_identity(&fewer, "fewer".into(), "r1".into())
        .unwrap();
    assert!(session.palace_native_scalar_channels().is_none());
    session.set_layer_visible(fewer_id, false).unwrap();
    session
        .add_portable_image_layer_with_identity(&mm, "mm".into(), "r1".into())
        .unwrap();
    assert!(session.palace_native_scalar_channels().is_none());
}

#[test]
fn compatible_units_are_normalized_without_rewriting_source_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let reference = temp.path().join("reference.zarr");
    let moving = temp.path().join("moving.zarr");
    write_placement_test_store(&reference, 1, 1, [1., 2., 3.]);
    write_placement_test_store(&moving, 1, 2, [0.001, 0.002, 0.003]);
    let path = moving.join("zarr.json");
    let authored = std::fs::read_to_string(&path)
        .unwrap()
        .replace("micrometer", "millimeter");
    std::fs::write(&path, &authored).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(&reference).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let id = session
        .add_portable_image_layer_with_identity(&moving, "moving".into(), "rev".into())
        .unwrap();
    for (level, expected) in [(0, [1., 2., 3.]), (1, [2., 4., 3.])] {
        let actual = session
            .portable_layer_level_transform(id, level)
            .unwrap()
            .scale;
        for d in 0..3 {
            assert!(
                (actual[d] - expected[d]).abs() < 1e-12,
                "{actual:?} != {expected:?}"
            );
        }
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), authored);
}

#[test]
fn declared_dtype_range_window_is_replaced_by_sampled_percentiles() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("camera.zarr");
    fs::create_dir_all(root.join("0")).unwrap();
    fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    fs::write(
            root.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0"}]}],"omero":{"channels":[{"active":true,"window":{"start":0,"end":65535,"min":0,"max":65535}}]}}"#,
        )
        .unwrap();
    fs::write(
            root.join("0/.zarray"),
            r#"{"zarr_format":2,"shape":[64,64],"chunks":[64,64],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
        )
        .unwrap();
    // camera data far below the uint16 maximum: 100..=499
    let values = (0..64 * 64).map(|i| 100 + (i % 400) as u16);
    fs::write(
        root.join("0/0.0"),
        values.flat_map(u16::to_le_bytes).collect::<Vec<_>>(),
    )
    .unwrap();

    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let channel = &session.layer_channels()[0].channels[0];
    assert!(channel.window_start >= 100.0 && channel.window_start < 120.0);
    assert!(channel.window_end > 480.0 && channel.window_end <= 499.0);
}

fn mixed_dtype_contrast_fixture(native: &str, coarse: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("0")).unwrap();
    fs::create_dir(root.join("1")).unwrap();
    fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    fs::write(root.join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"y","type":"space"},{"name":"x","type":"space"}],"datasets":[{"path":"0"},{"path":"1"}]}]}"#).unwrap();
    for (level, dtype, n) in [("0", native, 128), ("1", coarse, 64)] {
        fs::write(root.join(level).join(".zarray"), serde_json::to_vec(&serde_json::json!({"zarr_format":2,"shape":[n,n],"chunks":[n,n],"dtype":dtype,"compressor":null,"fill_value":0,"order":"C","filters":null})).unwrap()).unwrap();
    }
    let bytes: Vec<u8> = (0..4096)
        .flat_map(|i| {
            let value = 100 + (i % 400);
            match coarse {
                "<f4" => (value as f32 + 0.25).to_le_bytes().to_vec(),
                "<i2" => ((value - 600) as i16).to_le_bytes().to_vec(),
                "<u2" => (value as u16).to_le_bytes().to_vec(),
                _ => unreachable!(),
            }
        })
        .collect();
    fs::write(root.join("1/0.0"), bytes).unwrap();
    dir
}

#[test]
fn sampled_contrast_decodes_the_selected_pyramid_dtype() {
    for (native, coarse, offset) in [
        ("<u2", "<f4", 0.25),
        ("<f4", "<u2", 0.0),
        ("<u2", "<i2", -600.0),
    ] {
        let dir = mixed_dtype_contrast_fixture(native, coarse);
        let mut session = LocalSession::default();
        session.open_local_omezarr(dir.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let channels = session.layer_channels();
        let channel = &channels[0].channels[0];
        // Independent order-statistic oracle from known numeric intensities.
        let mut values: Vec<f64> = (0..4096).map(|i| (100 + i % 400) as f64 + offset).collect();
        values.sort_by(f64::total_cmp);
        assert_eq!(
            [channel.window_start, channel.window_end],
            [values[4095 / 100], values[4095 * 99 / 100]],
            "native={native}, coarse={coarse}"
        );
    }
}

#[test]
fn sampled_contrast_preserves_authored_mixed_pyramid_window() {
    let dir = mixed_dtype_contrast_fixture("<u2", "<f4");
    let path = dir.path().join(".zattrs");
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["omero"] = serde_json::json!({"channels":[{"active":true,"window":{"min":0,"max":65535,"start":321,"end":654}}]});
    fs::write(path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(dir.path()).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let channels = session.layer_channels();
    assert_eq!(
        [
            channels[0].channels[0].window_start,
            channels[0].channels[0].window_end
        ],
        [321.0, 654.0]
    );
}

#[test]
#[ignore = "manual read-only validation against the supplied real dataset"]
fn sampled_contrast_real_dataset_matches_expected_windows() {
    let root = std::env::var("ROZT_CONTRAST_TEST_DATASET").unwrap();
    let expected: Vec<[f64; 2]> =
        serde_json::from_str(&std::env::var("ROZT_CONTRAST_EXPECTED_WINDOWS").unwrap()).unwrap();
    let mut session = LocalSession::default();
    session
        .open_local_omezarr(std::path::Path::new(&root))
        .unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let channels = session.layer_channels();
    assert_eq!(channels[0].channels.len(), expected.len());
    for (channel, expected) in channels[0].channels.iter().zip(expected) {
        assert_eq!([channel.window_start, channel.window_end], expected);
        println!(
            "{:?}: {}..{}",
            channel.label, channel.window_start, channel.window_end
        );
    }
}

#[test]
fn timepoints_have_distinct_cache_entries_and_missing_windows_use_dtype_range() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("time-series.zarr");
    fs::create_dir_all(root.join("0")).unwrap();
    fs::create_dir_all(root.join("1")).unwrap();
    fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    fs::write(
            root.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"t","type":"time"},{"name":"c","type":"channel"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,0.25,0.5]}]},{"path":"1","coordinateTransformations":[{"type":"scale","scale":[1,1,0.5,1.0]}]}]}],"omero":{"channels":[{"active":true,"label":"signal"}]}}"#,
        )
        .unwrap();
    fs::write(
            root.join("0/.zarray"),
            r#"{"zarr_format":2,"shape":[2,1,2,2],"chunks":[1,1,2,2],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
        )
        .unwrap();
    fs::write(
            root.join("1/.zarray"),
            r#"{"zarr_format":2,"shape":[2,1,2,2],"chunks":[1,1,2,2],"dtype":"<u2","compressor":null,"fill_value":0,"order":"C","filters":null}"#,
        )
        .unwrap();
    let bytes = |values: [u16; 4]| {
        values
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    fs::write(root.join("0/0.0.0.0"), bytes([1000, 1010, 1020, 1030])).unwrap();
    fs::write(root.join("0/1.0.0.0"), bytes([1100, 1110, 1120, 1130])).unwrap();
    fs::write(root.join("1/0.0.0.0"), bytes([0, 10, 20, 30])).unwrap();
    fs::write(root.join("1/1.0.0.0"), bytes([100, 110, 120, 130])).unwrap();

    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let unpinned = session
        .layer_chunk_words_cached(limits, LayerId(0), 0, 0, &[0])
        .unwrap();
    assert_eq!(&**unpinned[0], &[1000, 1010, 1020, 1030]);
    fs::write(root.join("0/0.0.0.0"), bytes([2000, 2010, 2020, 2030])).unwrap();
    let replaced = session
        .layer_chunk_words_cached(limits, LayerId(0), 0, 0, &[0])
        .unwrap();
    assert_eq!(&**replaced[0], &[2000, 2010, 2020, 2030]);
    fs::write(root.join("0/0.0.0.0"), bytes([1000, 1010, 1020, 1030])).unwrap();
    session
        .bind_image_layer_identity(LayerId(0), "time-series", "published-r1")
        .unwrap();
    assert_eq!(session.timepoint_count(), 2);
    assert_eq!(session.timepoint(), 0);
    let channel = &session.layer_channels()[0].channels[0];
    assert_eq!([channel.window_start, channel.window_end], [0.0, 65_535.0]);
    assert_eq!(
        session.spatial_calibration().unwrap(),
        (
            [0.5, 0.25, 1.0],
            [Some("micrometer".into()), Some("micrometer".into()), None]
        )
    );

    let first = session
        .layer_chunk_words_cached(limits, LayerId(0), 0, 0, &[0])
        .unwrap();
    assert_eq!(&**first[0], &[1000, 1010, 1020, 1030]);
    session.set_timepoint(1).unwrap();
    let second = session
        .layer_chunk_words_cached(limits, LayerId(0), 0, 0, &[0])
        .unwrap();
    assert_eq!(&**second[0], &[1100, 1110, 1120, 1130]);
    assert_eq!(
        session.chunk_cache_stats().1,
        2,
        "each timepoint is read once"
    );
    assert!(session.set_timepoint(2).is_err());
    assert_eq!(session.timepoint(), 1);
}

/// A Zarr v2 store in the IDR layout (`.zarray`, blosc lz4 with byte shuffle, `/` key
/// separator, one chunk per z slice, `<u2`) is decoded through the same path. The chunk
/// on disk is a blosc frame, not raw bytes.
#[test]
fn zarr_v2_blosc_chunks_are_decoded_through_zarrs() {
    use std::sync::Arc;
    use zarrs::{
        array::{Array, ArrayMetadata},
        array_subset::ArraySubset,
        filesystem::FilesystemStore,
    };
    let shape = [2_u64, 3, 5, 7];
    let chunk = [1_u64, 1, 5, 7];
    let value = |c: u64, z: u64, y: u64, x: u64| (c * 1000 + z * 100 + y * 10 + x) as u16;
    let mut values = Vec::new();
    for c in 0..shape[0] {
        for z in 0..shape[1] {
            for y in 0..shape[2] {
                for x in 0..shape[3] {
                    values.push(value(c, z, y, x));
                }
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("6001240.zarr");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".zgroup"), r#"{"zarr_format":2}"#).unwrap();
    std::fs::write(
            root.join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,0.5,0.36,0.36]}]}],"version":"0.4"}],"omero":{"channels":[{"active":true,"color":"0000FF","label":"DAPI","window":{"start":0,"end":1500,"min":0,"max":65535}},{"active":true,"color":"FFFF00","label":"FITC","window":{"start":0,"end":1500,"min":0,"max":65535}}]}}"#,
        )
        .unwrap();
    // The `.zarray` is the IDR one, key for key. `zarrs` writes the chunks; its own
    // `store_metadata` would add a `node_type` key that real v2 stores never carry.
    let zarray = r#"{"zarr_format":2,"shape":[2,3,5,7],"chunks":[1,1,5,7],"dtype":"<u2","compressor":{"id":"blosc","cname":"lz4","clevel":5,"shuffle":1,"blocksize":0},"fill_value":0,"order":"C","filters":null,"dimension_separator":"/"}"#;
    let metadata = ArrayMetadata::V2(serde_json::from_str(zarray).unwrap());
    let store = Arc::new(FilesystemStore::new(&root).unwrap());
    let array = Array::new_with_metadata(store, "/0", metadata).unwrap();
    array
        .store_array_subset_elements::<u16>(&ArraySubset::new_with_shape(shape.to_vec()), &values)
        .unwrap();
    std::fs::write(root.join("0/.zarray"), zarray).unwrap();
    assert!(
        root.join("0/.zarray").is_file(),
        "v2 array metadata must be written"
    );
    let chunk_file = root.join("0/1/2/0/0");
    assert!(chunk_file.is_file(), "v2 slash-separated chunk key");
    assert_ne!(
        std::fs::metadata(&chunk_file).unwrap().len(),
        2 * chunk.iter().product::<u64>(),
        "the chunk on disk must not be raw"
    );

    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    assert_eq!(
        session.layer_channels()[0]
            .channels
            .iter()
            .map(|channel| channel.label.as_deref())
            .collect::<Vec<_>>(),
        [Some("DAPI"), Some("FITC")]
    );
    let profile = crate::routes::portable_xy_line_profile(
        &session,
        0,
        [0.0, 2.0],
        [6.0, 2.0],
        1.0,
        &[0, 1],
        1024,
    )
    .unwrap();
    assert_eq!(profile.samples.len(), 7);
    assert_eq!(profile.samples.last().unwrap().distance, 6.0);
    assert_eq!(profile.pixel_length, 6.0);
    assert_eq!(profile.physical_length, Some(2.16));
    assert_eq!(profile.physical_unit.as_deref(), Some("micrometer"));
    assert_eq!(
        profile.channels[0].values,
        vec![120.0, 121.0, 122.0, 123.0, 124.0, 125.0, 126.0]
    );
    assert_eq!(
        profile.channels[1].values,
        vec![1120.0, 1121.0, 1122.0, 1123.0, 1124.0, 1125.0, 1126.0]
    );
    let limits = LayerRenderLimits::new(4, 4);
    let chunks = [[0_u64, 0, 0], [0, 0, 1], [0, 0, 2]];
    let plans = session
        .local_layer_chunk_plan_for_chunks_at_level(limits, 0, &chunks, 64)
        .unwrap();
    let loaded = session
        .read_local_layer_chunks(&plans, 1 << 20, 1 << 24)
        .unwrap();
    assert_eq!(loaded.len(), chunks.len() * 2);
    assert_eq!(
        plans[0].request.source.chunk_key_encoding,
        LocalChunkKeyEncoding::V2Slash
    );
    for chunk_read in &loaded {
        let address = &chunk_read.address;
        let (c, z) = (address.coordinates[0], address.coordinates[1]);
        assert_eq!(address.logical_extent, vec![1, 1, 5, 7]);
        assert_eq!(
            address.asset_path,
            format!("0/{c}/{z}/0/0"),
            "v2 slash-separated key"
        );
        assert!(
            root.join(&address.asset_path).is_file(),
            "asset path names the chunk file"
        );
        let mut expected = Vec::new();
        for y in 0..5 {
            for x in 0..7 {
                expected.extend_from_slice(&value(c, z, y, x).to_le_bytes());
            }
        }
        assert_eq!(
            chunk_read.bytes, expected,
            "chunk {:?}",
            address.coordinates
        );
    }
}

/// Compressed stores read like raw ones. A small NGFF 0.5 store in the ome-zarr-scivis
/// layout (`attributes.ome`, arrays nested under `scale0/<name>`) is written with `zarrs`
/// under three codec chains — zstd, blosc (shuffled, zstd inside) and gzip + crc32c — and
/// the session's chunk reads must return the analytic values for every planned chunk, edge
/// chunks included. The raw asset reader would have returned the compressed bytes, which
/// fail the length check.
#[test]
fn compressed_chunks_are_decoded_through_zarrs() {
    use std::sync::Arc;
    use zarrs::{
        array::{codec, ArrayBuilder, DataType, FillValue},
        array_subset::ArraySubset,
        filesystem::FilesystemStore,
    };
    let shape = [2_u64, 4, 6, 10]; // c, z, y, x
    let chunk = [1_u64, 2, 4, 4]; // edge chunks along y and x
    let value = |c: u64, z: u64, y: u64, x: u64| (c * 1000 + z * 100 + y * 10 + x) as u16;
    let mut values = Vec::new();
    for c in 0..shape[0] {
        for z in 0..shape[1] {
            for y in 0..shape[2] {
                for x in 0..shape[3] {
                    values.push(value(c, z, y, x));
                }
            }
        }
    }
    type Chain = Vec<Arc<dyn codec::BytesToBytesCodecTraits>>;
    let chains: Vec<(&str, Chain)> = vec![
        ("zstd", vec![Arc::new(codec::ZstdCodec::new(5, false))]),
        (
            "blosc",
            vec![Arc::new(
                codec::BloscCodec::new(
                    zarrs::metadata::v3::array::codec::blosc::BloscCompressor::Zstd,
                    5.try_into().unwrap(),
                    None,
                    zarrs::metadata::v3::array::codec::blosc::BloscShuffleMode::Shuffle,
                    Some(2),
                )
                .unwrap(),
            )],
        ),
        (
            "gzip+crc32c",
            vec![
                Arc::new(codec::GzipCodec::new(6).unwrap()),
                Arc::new(codec::Crc32cCodec::new()),
            ],
        ),
    ];
    for (name, chain) in chains {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(format!("{name}.ome.zarr"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
                root.join("zarr.json"),
                r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"scale0/image","coordinateTransformations":[{"type":"scale","scale":[1.0,1.0,1.0,1.0]}]}]}],"omero":{"channels":[{"active":true,"color":"FF0000","window":{"start":0,"end":4000,"min":0,"max":65535}},{"active":true,"color":"00FF00","window":{"start":0,"end":4000,"min":0,"max":65535}}]}}}}"#,
            )
            .unwrap();
        std::fs::create_dir_all(root.join("scale0")).unwrap();
        std::fs::write(
            root.join("scale0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{}}"#,
        )
        .unwrap();
        let store = Arc::new(FilesystemStore::new(&root).unwrap());
        let mut builder = ArrayBuilder::new(
            shape.to_vec(),
            DataType::UInt16,
            chunk.to_vec().try_into().unwrap(),
            FillValue::from(0_u16),
        );
        builder.bytes_to_bytes_codecs(chain);
        let array = builder.build(store, "/scale0/image").unwrap();
        array.store_metadata().unwrap();
        array
            .store_array_subset_elements::<u16>(
                &ArraySubset::new_with_shape(shape.to_vec()),
                &values,
            )
            .unwrap();
        // The stored chunks are not the raw bytes.
        let chunk_file = root.join("scale0/image/c/0/0/0/0");
        assert!(chunk_file.is_file(), "{name}: chunk file missing");
        assert_ne!(
            std::fs::metadata(&chunk_file).unwrap().len(),
            2 * chunk.iter().product::<u64>(),
            "{name}: the chunk on disk must not be raw"
        );

        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let limits = LayerRenderLimits::new(4, 4);
        // Every spatial chunk, including the y and x edges.
        let chunks = [[0_u64, 0, 0], [1, 0, 0], [2, 0, 0], [2, 1, 1], [1, 1, 0]];
        let plans = session
            .local_layer_chunk_plan_for_chunks_at_level(limits, 0, &chunks, 64)
            .unwrap();
        let loaded = session
            .read_local_layer_chunks(&plans, 1 << 20, 1 << 24)
            .unwrap();
        assert_eq!(
            loaded.len(),
            chunks.len() * 2,
            "{name}: one read per chunk per channel"
        );
        for chunk_read in &loaded {
            let address = &chunk_read.address;
            let c = address.coordinates[0];
            let extent = &address.logical_extent;
            let start: Vec<u64> = address
                .coordinates
                .iter()
                .zip(&chunk)
                .map(|(coordinate, extent)| coordinate * extent)
                .collect();
            let mut expected = Vec::new();
            for z in start[1]..start[1] + extent[1] {
                for y in start[2]..start[2] + extent[2] {
                    for x in start[3]..start[3] + extent[3] {
                        expected.extend_from_slice(&value(c, z, y, x).to_le_bytes());
                    }
                }
            }
            assert_eq!(
                chunk_read.bytes, expected,
                "{name}: chunk {:?} decoded wrongly",
                address.coordinates
            );
        }
    }
}

#[test]
fn added_channel_source_inherits_current_timepoint() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("0");
    let companion = dir.path().join("1");
    for root in [&primary, &companion] {
        write_placement_test_store(root, 1, 1, [1., 1., 1.]);
        let path = root.join("zarr.json");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        metadata["attributes"]["multiscales"][0]["axes"][1] =
            serde_json::json!({"name":"t","type":"time","unit":"second"});
        fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    }
    let mut session = LocalSession::default();
    session.open_local_omezarr(&primary).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session.set_timepoint(3).unwrap();
    let added = session.add_portable_image_layer(&companion).unwrap();
    assert_eq!(session.layer_scene.sources[&added].timepoint, 3);
    assert_eq!(session.timepoint(), 3);
    let path = companion.join("0/zarr.json");
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    metadata["shape"][1] = 2.into();
    fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    assert!(session.add_portable_image_layer(&companion).is_err());
}

#[test]
fn sibling_phase_layer_preserves_uint8_alongside_uint16_fluorescence() {
    let fixtures = tempfile::tempdir().unwrap();
    let fluorescence = fixtures.path().join("0");
    let phase = fixtures.path().join("1");
    write_placement_test_store(&fluorescence, 2, 1, [1.244, 1.244, 1.]);
    write_placement_test_store(&phase, 1, 1, [1.244, 1.244, 1.]);
    for (root, name) in [
        (&fluorescence, "Site 1 Fluorescence"),
        (&phase, "Site 1 Phase"),
    ] {
        let path = root.join("zarr.json");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        metadata["attributes"]["multiscales"][0]["name"] = name.into();
        if root == &phase {
            metadata["attributes"]["omero"]["channels"][0]["label"] = "Phase".into();
            metadata["attributes"]["omero"]["channels"][0]["window"] =
                serde_json::json!({"start":0,"end":255,"min":0,"max":255});
        }
        fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    }
    let array_path = phase.join("0/zarr.json");
    let mut array: serde_json::Value =
        serde_json::from_slice(&fs::read(&array_path).unwrap()).unwrap();
    array["data_type"] = "uint8".into();
    fs::write(array_path, serde_json::to_vec(&array).unwrap()).unwrap();
    let phase_bytes: Vec<u8> = (0..256).map(|v| v as u8).collect();
    fs::write(phase.join("0/c/0/0/0/0"), &phase_bytes).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(&fluorescence).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let phase_layer = session
        .add_portable_image_layer_with_identity(&phase, "phase".into(), "phase-r1".into())
        .unwrap();
    let layers = session.layer_channels();
    assert_eq!(layers[0].name, "Site 1 Fluorescence");
    assert_eq!(layers[0].channels.len(), 2);
    assert_eq!(layers[1].name, "Site 1 Phase");
    assert_eq!(layers[1].channels[0].label.as_deref(), Some("Phase"));
    assert_eq!(layers[1].channels[0].window_end, 255.);
    let limits = LayerRenderLimits::new(4, 4);
    let requests = session
        .local_layer_render_requests_at_levels(limits, &[0, 0])
        .unwrap();
    assert_eq!(
        portable_scalar_type(&requests[0].source.dtype).unwrap(),
        PortableScalarType::Uint16
    );
    assert_eq!(
        portable_scalar_type(&requests[1].source.dtype).unwrap(),
        PortableScalarType::Uint8
    );
    let plan = session
        .layer_chunk_plan_for_chunks_at_level(limits, phase_layer, 0, &[[0, 0, 0]], 8)
        .unwrap();
    let loaded = session
        .read_local_layer_chunks(&[plan], 1 << 20, 1 << 24)
        .unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].bytes, phase_bytes);
    assert_eq!(
        session
            .portable_layer_level_transform(phase_layer, 0)
            .unwrap()
            .scale,
        [1.244, 1.244, 1.]
    );
}

/// A second layer reads its own dataset: the render plan carries two requests with distinct
/// roots, chunk plans and reads resolve per layer, and the page budget is enforced across the
/// scene.
#[test]
fn image_instance_is_bound_to_its_own_dataset_with_rigid_placement() {
    // Synthetic analytic gradients: this regression does not depend on the
    // optional downloaded cells3d fixture or any of the user's source volumes.
    let fixtures = tempfile::tempdir().unwrap();
    let cells = fixtures.path().join("reference-anisotropic.ome.zarr");
    let gradient = fixtures.path().join("two-channel-gradient.ome.zarr");
    write_placement_test_store(&cells, 1, 3, [0.5, 0.5, 1.5]);
    write_placement_test_store(&gradient, 2, 2, [0.25, 0.25, 0.5]);
    let mut session = LocalSession::default();
    assert!(
        session.add_portable_image_layer(&gradient).is_err(),
        "open first"
    );
    session.open_local_omezarr(&cells).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session
        .bind_image_layer_identity(LayerId(0), "cells", "cells-r1")
        .unwrap();
    let second = session
        .add_portable_image_layer_instance(
            &gradient,
            "gradient".into(),
            "gradient-r2".into(),
            "comparison".into(),
        )
        .unwrap();
    assert_eq!(second, LayerId(1));
    let limits = LayerRenderLimits::new(4, 4);
    let requests = session
        .local_layer_render_requests_at_levels(limits, &[0, 1])
        .unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .source
        .root
        .ends_with("reference-anisotropic.ome.zarr"));
    assert!(requests[1]
        .source
        .root
        .ends_with("two-channel-gradient.ome.zarr"));
    assert_eq!(requests[1].source.level, 1);
    assert_eq!(
        requests[1].layer.channels.len(),
        2,
        "both gradient channels are active"
    );
    assert!(session
        .local_layer_render_requests_at_levels(limits, &[0])
        .is_err());
    // Per-layer geometry comes from the layer's dataset.
    assert_eq!(
        session
            .portable_layer_level_transform(second, 0)
            .unwrap()
            .scale,
        [0.25, 0.25, 0.5]
    );
    assert_eq!(
        session.portable_layer_level_spacings(second).unwrap().len(),
        2
    );
    assert_eq!(
        session
            .portable_layer_level_spacings(LayerId(0))
            .unwrap()
            .len(),
        3
    );
    // A chunk plan and read for the second layer alone, at its own level.
    let plan = session
        .layer_chunk_plan_for_chunks_at_level(limits, second, 0, &[[0, 0, 0]], 8)
        .unwrap();
    assert_eq!(plan.request.layer.layer_id, second);
    let loaded = session
        .read_local_layer_chunks(std::slice::from_ref(&plan), 1 << 20, 1 << 24)
        .unwrap();
    assert_eq!(loaded.len(), 2, "one chunk per enabled channel");
    // The channel panel lists both layers.
    let summaries = session.layer_channels();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].dataset_id, "cells");
    assert_eq!(summaries[0].source_revision, "cells-r1");
    assert_eq!(summaries[1].instance_id, "comparison");
    assert_eq!(summaries[1].dataset_id, "gradient");
    assert_eq!(summaries[1].source_revision, "gradient-r2");
    assert!(summaries[1]
        .source_path
        .ends_with("two-channel-gradient.ome.zarr"));
    let authored = summaries[1].source_transform;
    session
        .set_image_layer_translation(second, [10.0, 20.0, 30.0])
        .unwrap();
    let placed = &session.layer_channels()[1];
    assert_eq!(placed.transform.translation, [10.0, 20.0, 30.0]);
    assert_eq!(placed.source_transform, authored);
    let original_source = session.layer_scene.sources.get(&second).unwrap().clone();
    let q = std::f64::consts::FRAC_1_SQRT_2;
    let pose = newvolim_scene::RigidPlacement::new([0., 0., q, q], [12., 13., 14.]).unwrap();
    session.set_image_layer_placement(second, pose).unwrap();
    let placed = session.layer_channels()[1].clone();
    assert_eq!(placed.source_transform, authored);
    assert_eq!(placed.transform.translation, authored.translation);
    assert_eq!(placed.transform.placement, pose.into());
    assert_eq!(
        session.layer_scene.sources.get(&second).unwrap(),
        &original_source
    );
    let level_transform = session.portable_layer_level_transform(second, 0).unwrap();
    assert_eq!(level_transform.scale, placed.transform.scale);
    assert_eq!(level_transform.translation, placed.transform.translation);
    assert_eq!(level_transform.placement, placed.transform.placement.into());
    assert_eq!(
        session.layer_channels()[0].transform.placement,
        newvolim_scene::RigidPlacement::IDENTITY.into()
    );
    session
        .set_image_layer_placement(second, newvolim_scene::RigidPlacement::IDENTITY)
        .unwrap();
    session.move_image_layer(second, -1).unwrap();
    assert_eq!(session.layer_channels()[0].instance_id, "comparison");
    session.move_image_layer(second, 1).unwrap();
    assert_eq!(session.layer_channels()[1].instance_id, "comparison");
    // Four page bindings: cells (1 channel) + gradient (2) is three. A repeated dataset is
    // admitted as a distinct instance, but only the one remaining channel slot starts on.
    let third = session.add_portable_image_layer(&gradient).unwrap();
    assert_eq!(
        session.layer_channels()[2]
            .channels
            .iter()
            .filter(|channel| channel.enabled)
            .count(),
        1
    );
    session.remove_image_layer(third).unwrap();
    session.remove_image_layer(second).unwrap();
    assert_eq!(session.layer_channels().len(), 1);
    assert!(session.remove_image_layer(LayerId(0)).is_err());
    let replacement = session.add_portable_image_layer(&gradient).unwrap();
    assert_eq!(
        replacement,
        LayerId(3),
        "removed instance IDs are never reused"
    );
}

#[test]
fn channel_state_edits_reach_the_render_plan_and_refuse_an_unrenderable_layer() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let before = session.layer_channels();
    assert_eq!(before.len(), 1);
    let layer = LayerId(before[0].layer_id);
    assert_eq!(before[0].channels.len(), 1);
    assert_eq!(
        (
            before[0].channels[0].window_start,
            before[0].channels[0].window_end
        ),
        (0.0, 65535.0)
    );

    let state = ChannelState {
        enabled: true,
        color_srgb: [10, 200, 30],
        window: ChannelWindow::new(1000.0, 4000.0).unwrap(),
        opacity: 0.25,
        inverted: false,
        volume_mode: newvolim_scene::ChannelVolumeMode::Volume,
        isosurface_value: 2500.0,
    };
    session.set_channel_state(layer, 0, state.clone()).unwrap();
    let after = session.layer_channels();
    assert_eq!(after[0].channels[0].color_srgb, [10, 200, 30]);
    assert_eq!(
        (
            after[0].channels[0].window_start,
            after[0].channels[0].window_end
        ),
        (1000.0, 4000.0)
    );
    assert_eq!(after[0].channels[0].opacity, 0.25);
    // The render plan is derived from the scene, so the edit is what every route renders.
    let plan = session
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .unwrap();
    assert_eq!(plan.image_layers[0].channels[0].state, state);

    // Invalid states and addresses are refused without touching the scene.
    let mut bad_window = state.clone();
    bad_window.window = ChannelWindow {
        start: 5.0,
        end: 1.0,
    };
    assert!(session.set_channel_state(layer, 0, bad_window).is_err());
    let mut bad_opacity = state.clone();
    bad_opacity.opacity = 1.5;
    assert!(session.set_channel_state(layer, 0, bad_opacity).is_err());
    assert!(session.set_channel_state(layer, 1, state.clone()).is_err());
    assert!(session
        .set_channel_state(LayerId(999), 0, state.clone())
        .is_err());
    assert_eq!(
        session
            .layer_render_plan(LayerRenderLimits::new(4, 4))
            .unwrap()
            .image_layers[0]
            .channels[0]
            .state,
        state
    );
    // Regression: switching off the only enabled channel must take the layer off screen
    // (it used to be refused, so the last channel kept rendering while its box showed off).
    let mut disabled = state.clone();
    disabled.enabled = false;
    session.set_channel_state(layer, 0, disabled).unwrap();
    assert!(!session.layer_channels()[0].channels[0].enabled);
    assert!(!session.has_visible_image_layer());
    assert!(session
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .unwrap()
        .image_layers
        .is_empty());
    // Re-enabling brings it back.
    session.set_channel_state(layer, 0, state.clone()).unwrap();
    assert!(session.has_visible_image_layer());
}

#[test]
fn local_open_reports_metadata_without_claiming_a_renderer() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(".zattrs"),
        r#"{"multiscales":[{"axes":[],"datasets":[]}],"omero":{"channels":[{},{}]}}"#,
    )
    .unwrap();

    let mut session = LocalSession::default();
    let summary = session.open_local_omezarr(root.path()).unwrap();

    assert_eq!(summary.multiscale_count, 1);
    assert_eq!(summary.channel_count, 2);
    assert!(!summary.renderer_connected);
    assert!(summary.dataset_root.is_some());
}

#[test]
fn local_open_maps_ngff_axis_order_to_xyz_shape() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
    fs::create_dir(root.path().join("0")).unwrap();
    fs::write(
            root.path().join("0/zarr.json"),
            r#"{"shape":[7,11,13],"data_type":"uint8","chunk_grid":{"configuration":{"chunk_shape":[1,2,3]}}}"#,
        )
        .unwrap();

    let mut session = LocalSession::default();
    let summary = session.open_local_omezarr(root.path()).unwrap();
    assert_eq!(summary.voxel_shape_xyz, Some([13, 11, 7]));
    assert_eq!(session.summary().voxel_shape_xyz, Some([13, 11, 7]));
}

#[test]
fn two_dimensional_ngff_is_admitted_as_a_singleton_z_volume() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"group","attributes":{"ome":{"version":"0.5","multiscales":[{"axes":[{"name":"c","type":"channel"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1.0,0.325,0.325]}]}]}],"omero":{"channels":[{"active":true}]}}}}"#,
        ).unwrap();
    fs::create_dir(root.path().join("0")).unwrap();
    fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[4,307,129],"data_type":"uint8","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,307,129]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}]}"#,
        ).unwrap();

    let mut session = LocalSession::default();
    let summary = session.open_local_omezarr(root.path()).unwrap();
    assert_eq!(summary.voxel_shape_xyz, Some([129, 307, 1]));
    let source = session.prepare_default_portable_image_layer().unwrap();
    assert_eq!(source.spatial_axes_xyz, [2, 1, VIRTUAL_SPATIAL_AXIS]);
    assert_eq!(
        [
            source.spatial_shape(0),
            source.spatial_shape(1),
            source.spatial_shape(2)
        ],
        [129, 307, 1]
    );
    assert_eq!(
        [
            source.spatial_chunk_shape(0),
            source.spatial_chunk_shape(1),
            source.spatial_chunk_shape(2)
        ],
        [129, 307, 1]
    );
    assert_eq!(
        session.annotation_scene.scene.layers()[0].transform.scale,
        [0.325, 0.325, 0.325]
    );
    assert_eq!(session.layer_channels()[0].channels[0].window_end, 255.0);
    assert_eq!(
        session.layer_channels()[0]
            .channels
            .iter()
            .map(|channel| channel.color_srgb)
            .collect::<Vec<_>>(),
        vec![[0, 255, 0], [255, 0, 255], [0, 255, 255], [255, 255, 0]]
    );
}

#[test]
fn channel_color_defaults_match_the_reference_viewer() {
    assert_eq!(default_channel_color(0), [0, 255, 0]);
    assert_eq!(default_channel_color(1), [255, 0, 255]);
    assert_eq!(default_channel_color(6), [0, 255, 0]);
    assert_eq!(color_from_channel_name("DAPI nuclei"), Some([25, 63, 255]));
    assert_eq!(color_from_channel_name("Alexa 488"), Some([0, 255, 0]));
    assert_eq!(color_from_channel_name("Cy3"), Some([255, 114, 0]));
    assert_eq!(color_from_channel_name("Cy5"), Some([255, 0, 255]));
    assert_eq!(color_from_channel_name("Hematoxylin"), Some([63, 89, 255]));
    assert_eq!(color_from_channel_name("Eosin"), Some([255, 89, 140]));
}

#[test]
fn portable_words_reorders_declared_non_xyz_storage_axes() {
    let source = LocalOmeZarrSource {
        root: "fixture".into(),
        multiscale_index: 0,
        level: 0,
        array_path: "0".into(),
        axes: vec!["x".into(), "z".into(), "y".into()],
        shape: vec![2, 2, 2],
        chunk_shape: vec![2, 2, 2],
        dtype: "uint16".into(),
        chunk_key_encoding: LocalChunkKeyEncoding::V3Slash,
        spatial_axes_xyz: [0, 2, 1],
        channel_axis: None,
        time_axis: None,
        timepoint: 0,
    };
    let address = LocalChunkAddress {
        asset_path: "0/c/0/0/0".into(),
        coordinates: vec![0, 0, 0],
        channel: 0,
        timepoint: 0,
        spatial_chunk_xyz: [0, 0, 0],
        logical_extent: vec![2, 2, 2],
    };
    // Storage order is X,Z,Y, so Y is contiguous. Portable order must be X,Y,Z.
    let bytes = [0_u16, 1, 2, 3, 4, 5, 6, 7]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let words = portable_words_xyz(&bytes, &address, &source).unwrap();
    assert_eq!(words, vec![0, 4, 1, 5, 2, 6, 3, 7]);
    let (assembled, dimensions, origin) =
        assemble_portable_xyz_tiles(&[(address, words)], &source).unwrap();
    assert_eq!(assembled, vec![0, 4, 1, 5, 2, 6, 3, 7]);
    assert_eq!(dimensions, [2, 2, 2]);
    assert_eq!(origin, [0, 0, 0]);
}

#[test]
fn native_xyz_bytes_match_word_reorder_for_every_axis_order() {
    // Element-by-element reference: the word reorder, narrowed back to u16.
    let orders: [(&[&str], [u32; 3]); 4] = [
        (&["c", "z", "y", "x"], [3, 2, 1]),
        (&["x", "z", "y"], [0, 2, 1]),
        (&["y", "z", "x"], [2, 0, 1]),
        (&["z", "x", "y"], [1, 2, 0]),
    ];
    for (axes, spatial_axes_xyz) in orders {
        let extent: Vec<u64> = axes
            .iter()
            .map(|axis| match *axis {
                "x" => 5,
                "y" => 3,
                "z" => 2,
                _ => 1,
            })
            .collect();
        let source = LocalOmeZarrSource {
            root: "fixture".into(),
            multiscale_index: 0,
            level: 0,
            array_path: "0".into(),
            axes: axes.iter().map(|axis| (*axis).into()).collect(),
            shape: extent.clone(),
            chunk_shape: extent.clone(),
            dtype: "uint16".into(),
            chunk_key_encoding: LocalChunkKeyEncoding::V3Slash,
            spatial_axes_xyz,
            channel_axis: (axes[0] == "c").then_some(0),
            time_axis: None,
            timepoint: 0,
        };
        let address = LocalChunkAddress {
            asset_path: "0/c/0/0/0".into(),
            coordinates: vec![0; axes.len()],
            channel: 0,
            timepoint: 0,
            spatial_chunk_xyz: [0, 0, 0],
            logical_extent: extent,
        };
        let bytes = (0_u16..30).flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        let expected = portable_words_xyz(&bytes, &address, &source)
            .unwrap()
            .into_iter()
            .flat_map(|word| (word as u16).to_le_bytes())
            .collect::<Vec<_>>();
        assert_eq!(
            portable_native_bytes_xyz(&bytes, &address, &source, NativeChunkScalar::U16).unwrap(),
            expected,
            "axes {axes:?}"
        );
    }
}

#[test]
fn portable_words_preserve_float_samples_and_convert_signed_and_wide_scalars() {
    let floats = [0.25_f32, -3.5, 1024.125];
    let bytes = floats
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<_>>();
    let words = portable_words(&bytes, "float32").unwrap();
    assert_eq!(
        words
            .iter()
            .copied()
            .map(f32::from_bits)
            .collect::<Vec<_>>(),
        floats
    );
    assert_eq!(
        portable_scalar_type("float32").unwrap(),
        PortableScalarType::Float32
    );

    let signed = [-2_i16, 7];
    let bytes = signed
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<_>>();
    let words = portable_words(&bytes, "int16").unwrap();
    assert_eq!(
        words.into_iter().map(f32::from_bits).collect::<Vec<_>>(),
        [-2.0, 7.0]
    );

    let wide = [1.5_f64, 2.25];
    let bytes = wide
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<_>>();
    let words = portable_words(&bytes, "float64").unwrap();
    assert_eq!(
        words.into_iter().map(f32::from_bits).collect::<Vec<_>>(),
        [1.5, 2.25]
    );
}

#[test]
fn annotation_crosshair_is_stored_in_physical_ngff_coordinates() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();

    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();
    let annotation = session.add_point_annotation("landmark", [4, 6, 2]).unwrap();

    assert_eq!(annotation.id, AnnotationId(0));
    assert_eq!(
        annotation.geometry,
        AnnotationGeometry::Point([31.0, 23.0, 20.0])
    );
    assert_eq!(
        session.annotation_voxel_points(&annotation).unwrap(),
        [[4, 6, 2]]
    );
    let polygon = session
        .add_polygon_annotation("roi", [[4, 6, 2], [5, 6, 2], [5, 7, 2]])
        .unwrap();
    assert_eq!(polygon.id, AnnotationId(1));
    assert_eq!(
        polygon.geometry,
        AnnotationGeometry::Polygon(vec![
            [31.0, 23.0, 20.0],
            [31.25, 23.0, 20.0],
            [31.25, 23.5, 20.0],
        ])
    );
    assert_eq!(
        session.annotation_voxel_points(&polygon).unwrap(),
        vec![[4, 6, 2], [5, 6, 2], [5, 7, 2]]
    );
    assert!(session
        .add_polygon_annotation("too few", [[4, 6, 2], [5, 6, 2]])
        .is_err());
    let too_many = session
        .add_polygon_annotation("too many", std::iter::repeat([4, 6, 2]))
        .unwrap_err();
    assert!(too_many.to_string().contains(&format!(
        "annotation has more than {MAX_ANNOTATION_VERTICES} vertices"
    )));
    assert_eq!(
        session.annotations(),
        &[annotation.clone(), polygon.clone()]
    );
    let line = Annotation::new(
        AnnotationId(9),
        "segment",
        AnnotationGeometry::Polyline(vec![[31.0, 23.0, 20.0], [31.25, 23.5, 25.0]]),
        [255, 0, 0],
    )
    .unwrap();
    assert_eq!(
        session.annotation_voxel_points(&line).unwrap(),
        vec![[4, 6, 2], [5, 7, 3]]
    );
    let rectangle = Annotation::new(
        AnnotationId(10),
        "rectangle",
        AnnotationGeometry::Rectangle {
            center: [31.0, 23.0, 20.0],
            half_axes: [[0.25, 0.0, 0.0], [0.0, 0.5, 0.0]],
        },
        [255, 0, 0],
    )
    .unwrap();
    assert_eq!(
        session.annotation_voxel_points(&rectangle).unwrap(),
        vec![[3, 5, 2], [5, 5, 2], [5, 7, 2], [3, 7, 2]]
    );
    let ellipse = Annotation::new(
        AnnotationId(11),
        "ellipse",
        AnnotationGeometry::Ellipse {
            center: [31.0, 23.0, 20.0],
            radii: [[0.25, 0.0, 0.0], [0.0, 0.5, 0.0]],
        },
        [255, 0, 0],
    )
    .unwrap();
    let ellipse_points = session.annotation_voxel_points(&ellipse).unwrap();
    assert_eq!(ellipse_points.len(), 32);
    assert_eq!(ellipse_points[0], [5, 6, 2]);
    assert_eq!(session.annotations(), &[annotation, polygon]);
}

#[test]
fn slice_rois_keep_anisotropic_physical_half_axes() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();

    let rectangle = session
        .add_rectangle_annotation("roi", [4, 6, 2], [8, 10, 2])
        .unwrap();
    assert_eq!(
        rectangle.geometry,
        AnnotationGeometry::Rectangle {
            center: [31.5, 24.0, 20.0],
            half_axes: [[0.5, 0.0, 0.0], [0.0, 1.0, 0.0]],
        }
    );
    assert_eq!(
        session.annotation_voxel_points(&rectangle).unwrap().len(),
        4
    );
    let ellipse = session
        .add_ellipse_annotation("ellipse", [4, 6, 2], [8, 10, 2])
        .unwrap();
    assert!(matches!(
        ellipse.geometry,
        AnnotationGeometry::Ellipse { .. }
    ));
    assert_eq!(session.annotation_voxel_points(&ellipse).unwrap().len(), 32);
    let xz_ellipse = session
        .add_ellipse_annotation("xz ellipse", [4, 6, 2], [8, 6, 5])
        .unwrap();
    assert_eq!(
        xz_ellipse.geometry,
        AnnotationGeometry::Ellipse {
            center: [31.5, 23.0, 27.5],
            radii: [[0.5, 0.0, 0.0], [0.0, 0.0, 7.5]],
        }
    );
    assert!(session
        .add_rectangle_annotation("invalid", [4, 6, 2], [4, 10, 2])
        .is_err());
}

#[test]
fn palace_ray_bridge_reorders_axes_and_converts_depth_distance() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"coordinateTransformations":[{"type":"scale","scale":[2.0,2.0,2.0]}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();

    // Palace coordinates follow the Z/Y/X source axis order and use only its local scale.
    // The session restores both the shared scale and translation before yielding X/Y/Z.
    let bridge = session
        .palace_ray_to_physical([10.0, 3.0, 1.0], [0.0, 0.0, 1.0])
        .unwrap();
    assert_eq!(bridge.ray.origin, [62.0, 46.0, 40.0]);
    assert_eq!(bridge.ray.direction, [1.0, 0.0, 0.0]);
    assert_eq!(bridge.physical_distance_per_palace_unit, 2.0);
}

#[test]
fn portable_voxel_ray_bridge_preserves_xyz_origin_and_anisotropic_distance() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5.0,0.5,0.25]},{"type":"translation","translation":[10.0,20.0,30.0]}]}]}]}"#,
        )
        .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();

    let physical = session
        .portable_voxel_ray_to_physical([2.0, 6.0, 4.0], [1.0, 0.0, 0.0])
        .unwrap();
    assert_eq!(physical.ray.origin, [30.5, 23.0, 30.0]);
    assert_eq!(physical.ray.direction, [1.0, 0.0, 0.0]);
    assert_eq!(physical.physical_distance_per_palace_unit, 0.25);
}

#[test]
fn annotation_deletion_uses_the_stable_scene_identifier() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,1]}]}]}]}"#,
        )
        .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();
    session.add_point_annotation("first", [1, 2, 3]).unwrap();
    let second = session.add_point_annotation("second", [4, 5, 6]).unwrap();

    let removed = session.remove_annotation(AnnotationId(0)).unwrap();
    assert_eq!(removed.label, "first");
    assert_eq!(session.annotations(), &[second]);
    assert!(session.remove_annotation(AnnotationId(0)).is_err());
}

#[test]
fn session_exposes_the_shared_bounded_layer_render_plan() {
    use newvolim_scene::{ChannelState, ChannelWindow, Layer, LayerId, LayerTransform};

    let mut session = LocalSession::default();
    session
        .annotation_scene
        .scene
        .insert_layer(Layer::image(
            LayerId(42),
            "raw",
            LayerTransform::new([0.5, 0.5, 2.0], [10.0, 20.0, 30.0]).unwrap(),
            vec![
                ChannelState::new(false, [0, 0, 0], ChannelWindow::new(0.0, 1.0).unwrap(), 1.0)
                    .unwrap(),
                ChannelState::new(true, [1, 2, 3], ChannelWindow::new(4.0, 5.0).unwrap(), 0.5)
                    .unwrap(),
            ],
        ))
        .unwrap();

    let plan = session
        .layer_render_plan(LayerRenderLimits::new(4, 4))
        .unwrap();
    assert_eq!(plan.image_layers.len(), 1);
    assert_eq!(plan.image_layers[0].layer_id, LayerId(42));
    assert_eq!(plan.image_layers[0].channels[0].source_index, 1);
    assert_eq!(
        plan.image_layers[0].transform.translation,
        [10.0, 20.0, 30.0]
    );
}

#[test]
fn local_layer_request_binds_c_axis_and_rejects_an_unbound_layer() {
    use newvolim_scene::{ChannelState, ChannelWindow, Layer, LayerId, LayerTransform};

    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"c"},{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}"#,
        )
        .unwrap();
    fs::create_dir(root.path().join("0")).unwrap();
    fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[2,5,7,11],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,7,11]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}]}"#,
        )
        .unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();
    session
        .annotation_scene
        .scene
        .insert_layer(Layer::image(
            LayerId(17),
            "bound raw",
            LayerTransform::IDENTITY,
            vec![
                ChannelState::new(false, [1, 2, 3], ChannelWindow::new(0.0, 1.0).unwrap(), 1.0)
                    .unwrap(),
                ChannelState::new(true, [4, 5, 6], ChannelWindow::new(2.0, 9.0).unwrap(), 0.5)
                    .unwrap(),
            ],
        ))
        .unwrap();
    assert!(matches!(
        session.local_layer_render_requests(LayerRenderLimits::new(4, 4)),
        Err(SessionError::LayerSource(message)) if message.contains("has no bound")
    ));

    session.bind_layer_to_open_dataset(LayerId(17)).unwrap();
    let requests = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].layer.layer_id, LayerId(17));
    assert_eq!(requests[0].layer.channels[0].source_index, 1);
    assert_eq!(requests[0].source.array_path, "0");
    assert_eq!(requests[0].source.spatial_axes_xyz, [3, 2, 1]);
    assert_eq!(requests[0].source.channel_axis, Some(0));
    assert_eq!(requests[0].source.shape, vec![2, 5, 7, 11]);
    assert_eq!(requests[0].source.chunk_shape, vec![1, 1, 7, 11]);
    assert_eq!(
        requests[0].source.chunk_key_encoding,
        LocalChunkKeyEncoding::V3Slash
    );

    let plans = session
        .local_layer_chunk_plan(
            LayerRenderLimits::new(4, 4),
            SpatialChunkRegion::new([0, 0, 0], [1, 1, 1]),
            1,
        )
        .unwrap();
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].chunks.len(), 1);
    assert_eq!(plans[0].chunks[0].coordinates, vec![1, 0, 0, 0]);
    assert_eq!(plans[0].chunks[0].asset_path, "0/c/1/0/0/0");
    assert_eq!(plans[0].chunks[0].spatial_chunk_xyz, [0, 0, 0]);
    assert_eq!(plans[0].chunks[0].logical_extent, vec![1, 1, 7, 11]);
    fs::create_dir_all(root.path().join("0/c/1/0/0")).unwrap();
    fs::write(root.path().join("0/c/1/0/0/0"), vec![9_u8; 154]).unwrap();
    let loaded = session.read_local_layer_chunks(&plans, 154, 154).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].bytes, vec![9_u8; 154]);
    let (descriptors, _) = session
        .native_layer_admission(LayerRenderLimits::new(4, 4))
        .unwrap();
    let portable = session
        .native_portable_page_admission(descriptors.clone(), &plans, &loaded)
        .unwrap();
    let scene = session
        .native_portable_scene_page_admission(descriptors, &plans, &loaded)
        .unwrap();
    assert_eq!(portable.frame.descriptors[0].page_offset, 0);
    assert_eq!(portable.frame.descriptors[0].page_count, 1);
    assert_eq!(portable.frame.page_submission.pages[0], vec![0x0909; 77]);
    assert!(portable.frame.page_submission.pages[1].is_empty());
    assert_eq!(portable.dimensions_xyz, [11, 7, 1]);
    assert_eq!(portable.scalar_type, PortableScalarType::Uint16);
    assert_eq!(portable.channels.len(), 1);
    assert_eq!(portable.channels[0].transfer.color_srgb, [4, 5, 6]);
    assert_eq!(portable.channels[0].transfer.window_start, 2.0);
    assert_eq!(portable.channels[0].transfer.window_end, 9.0);
    assert_eq!(scene.layers.len(), 1);
    assert_eq!(scene.layers[0].dimensions_xyz, [11, 7, 1]);
    assert_eq!(scene.layers[0].channels[0].page_offset, 0);
    assert_eq!(portable.channels[0].transfer.opacity, 0.5);
    assert!(matches!(
        session.read_local_layer_chunks(&plans, 153, 154),
        Err(SessionError::LayerSource(message)) if message.contains("per-asset budget")
    ));
    // A truncated chunk file is rejected by the codec pipeline (zarrs), never padded.
    fs::write(root.path().join("0/c/1/0/0/0"), vec![9_u8; 153]).unwrap();
    assert!(matches!(
        session.read_local_layer_chunks(&plans, 154, 154),
        Err(SessionError::LayerSource(message)) if message.starts_with("chunk 0/c/1/0/0/0:")
    ));
    assert!(matches!(
        session.local_layer_chunk_plan(
            LayerRenderLimits::new(4, 4),
            SpatialChunkRegion::new([0, 0, 0], [1, 1, 1]),
            0,
        ),
        Err(SessionError::LayerSource(message)) if message.contains("capacity")
    ));
    assert!(matches!(
        session.local_layer_chunk_plan(
            LayerRenderLimits::new(4, 4),
            SpatialChunkRegion::new([1, 0, 0], [1, 1, 1]),
            4,
        ),
        Err(SessionError::LayerSource(message)) if message.contains("outside source chunk grid")
    ));
}

#[test]
fn annotation_document_round_trip_is_dataset_bound_and_preserves_next_id() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[1,1,1]}]}]}]}"#,
        )
        .unwrap();
    let document_path = root.path().join("annotations.newvolim.json");
    let mut source = LocalSession::default();
    source.open_local_omezarr(root.path()).unwrap();
    let annotation = source.add_point_annotation("saved", [3, 4, 5]).unwrap();
    let rectangle = source
        .add_rectangle_annotation("rectangle", [1, 1, 2], [4, 5, 2])
        .unwrap();
    let ellipse = source
        .add_ellipse_annotation("ellipse", [1, 1, 2], [4, 5, 2])
        .unwrap();
    source.export_annotations(&document_path).unwrap();

    let mut restored = LocalSession::default();
    restored.open_local_omezarr(root.path()).unwrap();
    restored.import_annotations(&document_path).unwrap();
    assert_eq!(restored.annotations(), &[annotation, rectangle, ellipse]);
    assert_eq!(
        restored
            .annotation_voxel_points(&restored.annotations()[0])
            .unwrap(),
        [[3, 4, 5]]
    );
    assert_eq!(
        restored.add_point_annotation("next", [1, 1, 1]).unwrap().id,
        AnnotationId(3)
    );

    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join(".zattrs"), r#"{"multiscales":[]}"#).unwrap();
    let mut wrong_dataset = LocalSession::default();
    wrong_dataset.open_local_omezarr(other.path()).unwrap();
    assert!(wrong_dataset.import_annotations(&document_path).is_err());
}

#[test]
fn committed_cells3d_fixture_opens_with_its_real_xyz_extent() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();

    let summary = session.open_local_omezarr(root).unwrap();

    assert_eq!(summary.voxel_shape_xyz, Some([128, 128, 32]));
    assert_eq!(summary.channel_count, 1);
    assert_eq!(summary.multiscale_count, 1);
}

#[test]
fn qupath_annotations_project_from_level_zero_pixels_into_anisotropic_physical_space() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    let point = QuPathAnnotation::point(8.0, 6.0, newvolim_scene::authoring::Plane::at(2, 0));
    session.set_authored_annotations(&[point]).unwrap();
    assert_eq!(session.annotations().len(), 1);
    let AnnotationGeometry::Point(actual) = session.annotations()[0].geometry else {
        panic!("point")
    };
    for (value, expected) in actual.into_iter().zip([2.08, 1.56, 0.725]) {
        assert!((value - expected).abs() < 1e-10, "{value} vs {expected}");
    }
    let polygon = QuPathAnnotation {
        geometry: QuPathGeometry::Polygon(vec![
            vec![
                [0.0, 0.0],
                [10.0, 0.0],
                [10.0, 10.0],
                [0.0, 10.0],
                [0.0, 0.0],
            ],
            vec![[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [2.0, 2.0]],
        ]),
        plane: newvolim_scene::authoring::Plane::at(2, 0),
        ..QuPathAnnotation::default()
    };
    session.set_authored_annotations(&[polygon]).unwrap();
    assert!(matches!(
        session.annotations()[0].geometry,
        AnnotationGeometry::Polygon(_)
    ));
    assert!(
        matches!(
            session.annotations()[1].geometry,
            AnnotationGeometry::Polyline(_)
        ),
        "a hole keeps its outline in 3D"
    );

    let span = QuPathAnnotation {
        geometry: QuPathGeometry::Point([8.0, 6.0]),
        plane: newvolim_scene::authoring::Plane::at(2, 0),
        z_extent: 3,
        ..QuPathAnnotation::default()
    };
    session.set_authored_annotations(&[span]).unwrap();
    assert_eq!(
        session.annotations().len(),
        3,
        "start, end and depth connector"
    );
    let AnnotationGeometry::Point(end) = session.annotations()[1].geometry else {
        panic!("end point")
    };
    assert!((end[2] - 1.595).abs() < 1e-10);
    let AnnotationGeometry::Polyline(ref connector) = session.annotations()[2].geometry else {
        panic!("span connector")
    };
    assert_eq!(connector.len(), 2);
    assert!((connector[0][2] - 0.725).abs() < 1e-10);
    assert!((connector[1][2] - 1.595).abs() < 1e-10);
}

#[test]
fn explicit_portable_preparation_binds_one_metadata_derived_image_layer() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();

    session.prepare_default_portable_image_layer().unwrap();
    let (descriptors, requests) = session
        .native_layer_admission(LayerRenderLimits::new(4, 4))
        .unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(requests.len(), 1);
    assert_eq!(descriptors[0].layer_id, LayerId(0));
    assert!(session.prepare_default_portable_image_layer().is_err());
}

#[test]
fn portable_preparation_and_admission_keep_two_active_ome_channels_separate() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
            root.path().join(".zattrs"),
            r#"{"multiscales":[{"axes":[{"name":"c"},{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}],"omero":{"channels":[{"active":true,"color":"FF0000","window":{"start":0,"end":1,"min":0,"max":1}},{"active":true,"color":"00FF00","window":{"start":0,"end":1,"min":0,"max":1}}]}}"#,
        )
        .unwrap();
    fs::create_dir(root.path().join("0")).unwrap();
    fs::write(
            root.path().join("0/zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","shape":[2,1,2,2],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,2,2]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}]}"#,
        )
        .unwrap();
    for (channel, value) in [(0, 1_u8), (1, 2_u8)] {
        let directory = root.path().join(format!("0/c/{channel}/0/0"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("0"),
            vec![value, 0, value, 0, value, 0, value, 0],
        )
        .unwrap();
    }
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let (descriptors, requests) = session.native_layer_admission(limits).unwrap();
    assert_eq!(requests[0].layer.channels.len(), 2);
    assert_eq!(descriptors[0].page_count, 2);
    let plans = session
        .local_layer_chunk_plan(limits, SpatialChunkRegion::new([0, 0, 0], [1, 1, 1]), 2)
        .unwrap();
    let loaded = session.read_local_layer_chunks(&plans, 8, 16).unwrap();
    let volume = session
        .native_portable_page_admission(descriptors, &plans, &loaded)
        .unwrap();
    assert_eq!(volume.dimensions_xyz, [2, 2, 1]);
    assert_eq!(volume.channels.len(), 2);
    assert_eq!(volume.channels[0].page_offset, 0);
    assert_eq!(volume.channels[1].page_offset, 1);
    assert_eq!(volume.frame.page_submission.pages[0], vec![1; 4]);
    assert_eq!(volume.frame.page_submission.pages[1], vec![2; 4]);
    assert_eq!(volume.channels[0].transfer.color_srgb, [255, 0, 0]);
    assert_eq!(volume.channels[1].transfer.color_srgb, [0, 255, 0]);

    session
        .retain_isosurface_target(LayerId(0), 1, 0.625)
        .unwrap();
    let layer = &session.annotation_scene.scene.layers()[0];
    assert!(layer.visible);
    assert!(!layer.channels[0].enabled);
    assert!(layer.channels[1].enabled);
    assert_eq!(
        layer.channels[1].volume_mode,
        newvolim_scene::ChannelVolumeMode::Isosurface
    );
    assert_eq!(layer.channels[1].isosurface_value, 0.625);
    assert_eq!(layer.channels[1].opacity, 1.0);
    assert!(session
        .retain_isosurface_target(LayerId(0), 2, 0.5)
        .is_err());
}

/// Admitting a level must move the source array *and* its physical transform together. The
/// fixture's level one halves x and y but keeps z, so a layer admitted there must report half
/// the voxel extent in x and y at twice the spacing, leaving the physical extent unchanged.
#[test]
fn portable_layer_admission_follows_the_chosen_level_in_both_array_and_transform() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let physical_extent = |level: u32| {
        let mut session = LocalSession::default();
        session.open_local_omezarr(&root).unwrap();
        let source = session
            .prepare_portable_image_layer_at_level(level)
            .unwrap();
        let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
        let voxels: [u64; 3] = std::array::from_fn(|axis| source.shape[spatial[axis]]);
        let layer = session
            .annotation_scene
            .scene
            .layers()
            .first()
            .unwrap()
            .clone();
        let scale = layer.transform.scale;
        (
            voxels,
            std::array::from_fn::<f64, 3, _>(|axis| voxels[axis] as f64 * scale[axis].abs()),
            scale,
        )
    };
    let (fine_voxels, fine_extent, fine_scale) = physical_extent(0);
    let (coarse_voxels, coarse_extent, coarse_scale) = physical_extent(1);
    assert_eq!(fine_voxels, [128, 128, 32]);
    assert_eq!(coarse_voxels, [64, 64, 32]);
    // Half the voxels at twice the spacing in x and y; z untouched in both.
    assert!((coarse_scale[0] - fine_scale[0] * 2.0).abs() < 1e-9);
    assert!((coarse_scale[2] - fine_scale[2]).abs() < 1e-9);
    // The physical extent the layer occupies must be identical at both levels, which is the
    // property a level-zero transform on a coarser array would break.
    for axis in 0..3 {
        assert!(
            (fine_extent[axis] - coarse_extent[axis]).abs() < 1e-6,
            "axis {axis} extent moved: {fine_extent:?} versus {coarse_extent:?}"
        );
    }
}

/// Per-level spacings come from each dataset's own NGFF transform. The committed fixture is
/// deliberately anisotropic per level: level one halves x and y but keeps z, and only level
/// two halves z. Deriving every level's spacing from level zero would therefore pick the wrong
/// level for a camera looking along z.
#[test]
fn portable_level_spacings_follow_each_datasets_own_ngff_transform() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    let spacings = session.portable_level_spacings().unwrap();
    assert_eq!(spacings.len(), 3);
    let close = |actual: [f32; 3], expected: [f32; 3]| {
        actual
            .iter()
            .zip(expected)
            .all(|(actual, expected)| (actual - expected).abs() < 1e-6)
    };
    assert!(close(spacings[0], [0.26, 0.26, 0.29]), "{:?}", spacings[0]);
    assert!(close(spacings[1], [0.52, 0.52, 0.29]), "{:?}", spacings[1]);
    assert!(close(spacings[2], [1.04, 1.04, 0.58]), "{:?}", spacings[2]);
    // z is unchanged between levels zero and one, which is the property a shared level-zero
    // spacing would destroy.
    assert_eq!(spacings[0][2], spacings[1][2]);
    assert_ne!(spacings[0][0], spacings[1][0]);

    // The selection rule consumes these directly. Looking along x, a 0.6-unit footprint
    // admits level one; looking along z it admits level two, because z stays fine longer.
    let along_x = [[1.0, 0.0, 0.0]];
    let along_z = [[0.0, 0.0, 1.0]];
    assert_eq!(
        palace_core::gpu::select_portable_level(&spacings, &along_x, 0.6, 1.0),
        Some(1)
    );
    assert_eq!(
        palace_core::gpu::select_portable_level(&spacings, &along_z, 0.6, 1.0),
        Some(2)
    );
}

/// The pyramid is now addressable. Nothing previously set `LocalOmeZarrSource::level` to
/// anything but zero, so the desktop could not express a level choice; camera-driven level
/// selection has nothing to select from without this.
#[test]
fn local_source_admits_each_declared_pyramid_level() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(&root).unwrap();
    let metadata = session.dataset_source.metadata().unwrap();
    let fine = LocalOmeZarrSource::for_level(&root, metadata, 0).unwrap();
    let coarse = LocalOmeZarrSource::for_level(&root, metadata, 1).unwrap();
    assert_eq!(fine.level, 0);
    assert_eq!(coarse.level, 1);
    assert_eq!(fine.array_path, "0");
    assert_eq!(coarse.array_path, "1");
    // The committed fixture halves x and y between these levels but keeps z, which is what
    // makes it an anisotropic pyramid worth selecting between.
    let spatial = |source: &LocalOmeZarrSource| -> [u64; 3] {
        source
            .spatial_axes_xyz
            .map(|axis| source.shape[axis as usize])
    };
    assert_eq!(spatial(&fine), [128, 128, 32]);
    assert_eq!(spatial(&coarse), [64, 64, 32]);
    // Chunk shape is declared per array and happens to match here; assert it rather than
    // assume a planner can reuse the finest level's grid.
    assert_eq!(fine.chunk_shape, coarse.chunk_shape);
    // Level zero still goes through the same path.
    assert_eq!(
        LocalOmeZarrSource::level_zero(&root, metadata).unwrap(),
        fine
    );
    // A level the dataset does not declare is refused rather than clamped.
    assert!(LocalOmeZarrSource::for_level(&root, metadata, 99).is_err());
}

/// Plan-ordered page assembly. The existing admission builds a dense box; this concatenates
/// demanded chunks in the exact layout `PortableChunkPlan` computed, which is what the
/// residency map and the portable shader address. Each chunk's placement is pinned, so a
/// concatenation in read order rather than plan order would be caught.
#[test]
fn portable_chunk_plan_pages_place_each_demanded_chunk_where_the_plan_says() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let demanded = [[0, 0, 0], [1, 0, 0], [0, 1, 0]];
    let plans = session
        .local_layer_chunk_plan_for_chunks(limits, &demanded, 64)
        .unwrap();
    let plan = &plans[0];
    let loaded = session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .unwrap();

    let source = &plan.request.source;
    let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
    let dimensions: [u32; 3] = std::array::from_fn(|axis| source.shape[spatial[axis]] as u32);
    let chunk_shape: [u32; 3] =
        std::array::from_fn(|axis| source.chunk_shape[spatial[axis]] as u32);
    let grid = palace_core::gpu::PortableChunkGrid::new(dimensions, chunk_shape).unwrap();
    let [x_count, y_count, _] = grid.counts_xyz();
    let indices = demanded
        .iter()
        .map(|chunk| {
            palace_core::gpu::PortableFeedbackKey::new(
                linear_chunk_index(*chunk, x_count, y_count).unwrap(),
                0,
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let palace_core::gpu::PortableChunkPlanOutcome::Planned(chunk_plan) =
        palace_core::gpu::PortableChunkPlan::from_demand(0, grid, indices, 1).unwrap()
    else {
        panic!("three fixture chunks must fit the portable bound");
    };

    let channel = plan.request.layer.channels[0].source_index;
    let pages = session
        .portable_chunk_plan_pages(plan, &loaded, &chunk_plan, channel)
        .unwrap();
    assert_eq!(pages.len(), chunk_plan.page_words().len());
    let voxels_per_chunk = chunk_shape.iter().product::<u32>() as usize;
    assert_eq!(
        pages.iter().map(Vec::len).sum::<usize>(),
        voxels_per_chunk * demanded.len(),
        "every demanded chunk must contribute its whole logical extent"
    );

    // Each chunk's own scalars must appear at the page and word the plan assigned it.
    for planned in chunk_plan.chunks() {
        let located = loaded
            .iter()
            .find(|entry| {
                entry.address.channel == channel
                    && linear_chunk_index(entry.address.spatial_chunk_xyz, x_count, y_count)
                        == Some(planned.chunk_index)
            })
            .unwrap();
        let words = portable_words_xyz(&located.bytes, &located.address, source).unwrap();
        let start = planned.first_word as usize;
        assert_eq!(
            &pages[planned.page as usize][start..start + words.len()],
            words.as_slice(),
            "chunk {} was not placed at page {} word {}",
            planned.chunk_index,
            planned.page,
            planned.first_word
        );
    }
}

#[test]
fn portable_chunk_plan_pages_refuse_a_mismatched_grid_or_an_unread_chunk() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let plans = session
        .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0]], 64)
        .unwrap();
    let plan = &plans[0];
    let loaded = session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .unwrap();
    let channel = plan.request.layer.channels[0].source_index;
    let source = &plan.request.source;
    let spatial: [usize; 3] = source.spatial_axes_xyz.map(|axis| axis as usize);
    let dimensions: [u32; 3] = std::array::from_fn(|axis| source.shape[spatial[axis]] as u32);
    let chunk_shape: [u32; 3] =
        std::array::from_fn(|axis| source.chunk_shape[spatial[axis]] as u32);

    // A grid that disagrees with the source would compute different offsets, so it is refused
    // rather than producing pages the residency map would address incorrectly.
    let wrong = palace_core::gpu::PortableChunkGrid::new(
        dimensions,
        [chunk_shape[0] / 2, chunk_shape[1], chunk_shape[2]],
    )
    .unwrap();
    let palace_core::gpu::PortableChunkPlanOutcome::Planned(mismatched) =
        palace_core::gpu::PortableChunkPlan::from_demand(
            0,
            wrong,
            [palace_core::gpu::PortableFeedbackKey::new(0, 0).unwrap()],
            1,
        )
        .unwrap()
    else {
        panic!("one chunk must plan");
    };
    assert!(session
        .portable_chunk_plan_pages(plan, &loaded, &mismatched, channel)
        .is_err());

    // A plan demanding a chunk that was never read must be refused, not silently short.
    let grid = palace_core::gpu::PortableChunkGrid::new(dimensions, chunk_shape).unwrap();
    let palace_core::gpu::PortableChunkPlanOutcome::Planned(unread) =
        palace_core::gpu::PortableChunkPlan::from_demand(
            0,
            grid,
            [
                palace_core::gpu::PortableFeedbackKey::new(0, 0).unwrap(),
                palace_core::gpu::PortableFeedbackKey::new(1, 0).unwrap(),
            ],
            1,
        )
        .unwrap()
    else {
        panic!("two chunks must plan");
    };
    assert!(session
        .portable_chunk_plan_pages(plan, &loaded, &unread, channel)
        .is_err());
}

/// Demand-driven planning produces whatever set the renderer missed, which is generally not
/// a box. This proves the explicit planner is address-identical to the region planner over a
/// box, so the two cannot drift apart in path encoding, axis order or edge extents.
#[test]
fn explicit_chunk_plan_matches_the_region_plan_over_the_same_box() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let region = session
        .local_layer_chunk_plan(limits, SpatialChunkRegion::new([0, 0, 0], [2, 1, 1]), 64)
        .unwrap();
    let explicit = session
        .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0], [1, 0, 0]], 64)
        .unwrap();
    assert_eq!(region, explicit);
    assert!(!region.is_empty() && !region[0].chunks.is_empty());
}

#[test]
fn explicit_chunk_plan_is_order_independent_deduplicated_and_bounded() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let ascending = session
        .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0], [1, 0, 0]], 64)
        .unwrap();
    // A demanded set arrives in whatever order the request table happened to hold it, and
    // repeats are normal because several pixels miss the same chunk.
    let shuffled = session
        .local_layer_chunk_plan_for_chunks(
            limits,
            &[[1, 0, 0], [0, 0, 0], [1, 0, 0], [0, 0, 0]],
            64,
        )
        .unwrap();
    assert_eq!(ascending, shuffled);
    // A chunk outside the source grid is rejected rather than clamped.
    assert!(session
        .local_layer_chunk_plan_for_chunks(limits, &[[9_999, 0, 0]], 64)
        .is_err());
    // The address bound is enforced, and an empty demand is not a plan.
    assert!(session
        .local_layer_chunk_plan_for_chunks(limits, &[[0, 0, 0], [1, 0, 0]], 1)
        .is_err());
    assert!(session
        .local_layer_chunk_plan_for_chunks(limits, &[], 64)
        .is_err());
}

#[test]
fn portable_admission_assembles_adjacent_authorized_spatial_chunks() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    let limits = LayerRenderLimits::new(4, 4);
    let (descriptors, _) = session.native_layer_admission(limits).unwrap();
    let plans = session
        .local_layer_chunk_plan(limits, SpatialChunkRegion::new([0, 0, 0], [2, 1, 1]), 4)
        .unwrap();
    let loaded = session
        .read_local_layer_chunks(&plans, 16 * 1024 * 1024, 64 * 1024 * 1024)
        .unwrap();
    let volume = session
        .native_portable_page_admission(descriptors, &plans, &loaded)
        .unwrap();
    assert_eq!(volume.dimensions_xyz, [64, 32, 8]);
    assert_eq!(volume.frame.descriptors[0].page_count, 1);
}

#[test]
fn opened_fixture_clamps_direct_slice_crosshairs_to_its_declared_extent() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();

    assert_eq!(
        session.clamp_crosshair_xyz([15, 31, 16]).unwrap(),
        [15, 31, 16]
    );
    assert_eq!(
        session.clamp_crosshair_xyz([u32::MAX, 128, 32]).unwrap(),
        [127, 127, 31]
    );
}

#[test]
fn opened_fixture_reports_physical_aspect_ratios_for_linked_slice_panes() {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/cells3d-anisotropic.ome.zarr");
    let mut session = LocalSession::default();
    session.open_local_omezarr(root).unwrap();

    let [xy, xz, yz] = session.orthogonal_physical_aspect_ratios();
    assert!((xy - 1.0).abs() < 1e-12);
    assert!((xz - (128.0 * 0.26 / (32.0 * 0.29))).abs() < 1e-12);
    assert!((yz - (128.0 * 0.26 / (32.0 * 0.29))).abs() < 1e-12);
}
#[test]
fn mesh_document_merge_preserves_existing_scene_and_is_transactional() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(".zattrs"), r#"{"multiscales":[{"axes":[{"name":"z","unit":"micrometer"},{"name":"y","unit":"micrometer"},{"name":"x","unit":"micrometer"}],"datasets":[{"path":"0","coordinateTransformations":[{"type":"scale","scale":[5,2,0.5]},{"type":"translation","translation":[30,20,10]}]}]}]}"#).unwrap();
    let mut session = LocalSession::default();
    session.open_local_omezarr(root.path()).unwrap();
    let existing = session.add_point_annotation("keep", [0, 0, 0]).unwrap();
    let path = root.path().join("mesh.json");
    let mut document = serde_json::json!({
        "formatVersion":2,"datasetRoot":root.path().canonicalize().unwrap().display().to_string(),"coordinateUnits":"micrometer",
        "annotations":[{"id":0,"label":"fit","geometry":{"TriangleMesh":{"vertices":[[10.,20.,30.],[11.,20.,30.],[10.,22.,35.]],"triangles":[[0,1,2]],"wireframe":true}},"color_srgb":[0,255,255],"visible":true}]
    });
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    session.merge_annotations(&path).unwrap();
    assert_eq!(session.annotations()[0], existing);
    assert_eq!(session.annotations()[1].id, AnnotationId(1));
    let AnnotationGeometry::TriangleMesh { vertices, .. } = &session.annotations()[1].geometry
    else {
        panic!("mesh")
    };
    assert_eq!(vertices[2], [10., 22., 35.]); // physical coordinates receive no second scale/origin
    assert!(session
        .annotation_voxel_points(&session.annotations()[1])
        .unwrap()
        .is_empty());
    session.export_annotations(&path).unwrap();
    let encoded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(encoded["formatVersion"], 2);
    assert_eq!(encoded["coordinateUnits"], "micrometer");
    let mut restored = LocalSession::default();
    restored.open_local_omezarr(root.path()).unwrap();
    restored.import_annotations(&path).unwrap();
    assert_eq!(restored.annotations(), session.annotations());
    for invalid in ["nanometer", ""] {
        document["coordinateUnits"] = serde_json::json!(invalid);
        fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        let before = session.annotations().to_vec();
        assert!(session.merge_annotations(&path).is_err());
        assert_eq!(before, session.annotations());
    }
    document["coordinateUnits"] = serde_json::json!("micrometer");
    document["annotations"][0]["geometry"]["TriangleMesh"]["triangles"] =
        serde_json::json!([[0, 1, 99]]);
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    let before = session.annotations().to_vec();
    assert!(session.merge_annotations(&path).is_err());
    assert_eq!(before, session.annotations());
}

#[test]
fn graph_centerline_radius_is_screen_space_in_both_world_packets_and_projection() {
    use palace_core::gpu::world_annotation::{SCREEN_RADIUS, WORLD_RECORD_WORDS};
    use newvolim_render::{TRACE_GRAPH_LINE_SCREEN_RADIUS, TRACE_GRAPH_NODE_SCREEN_RADIUS};
    for spacing in [0.001, 1.0, 1000.0] {
        let root = tempfile::tempdir().unwrap();
        write_placement_test_store(root.path(), 1, 1, [spacing;3]);
        let mut session = LocalSession::default();
        session.open_local_omezarr(root.path()).unwrap();
        session.prepare_default_portable_image_layer().unwrap();
        let graph = serde_json::from_value(serde_json::json!({
          "graphId":"screen-stroke", "coordinateSystem":{"id":"test","datasetId":"test","sourceRevision":"r","axes":["x","y","z"],"units":[null,null,null],"space":"levelZeroVoxelCenter"},
          "showThroughVolume":true,"nodes":[{"id":"a","position":[2.,4.,2.]},{"id":"b","position":[6.,4.,2.]}],"edges":[{"id":"ab","source":"a","target":"b"}]
        })).unwrap();
        session.set_authored_annotations(&[QuPathAnnotation { semantic:Some(newvolim_protocol::AnnotationSemantic::Graph(graph)), ..Default::default() }]).unwrap();
        let graph_only = session.clone();
        session.add_point_annotation("physical point",[4,4,2]).unwrap();
        for words in [session.world_graph_annotations().unwrap().words.as_ref(), session.portable_world_annotations().unwrap().words().as_ref()] {
            let mut count = 0;
            for row in words.chunks_exact(WORLD_RECORD_WORDS) {
                if row[1] == 1 {
                    assert_ne!(row[0]&SCREEN_RADIUS,0,"graph radii must bypass world projection at every calibration");
                    let radius=if row[0]&255 == 1 {TRACE_GRAPH_NODE_SCREEN_RADIUS} else {TRACE_GRAPH_LINE_SCREEN_RADIUS};
                    assert_eq!(f32::from_bits(row[3]),radius);
                    count+=1;
                } else {
                    assert_eq!(row[0]&SCREEN_RADIUS,0,"ordinary physical marker unchanged");
                    assert_eq!(f32::from_bits(row[3]),0.5);
                }
            }
            assert!(count>0);
        }
        for zoom in [0.25,1.0,4.0] {
            let controls=palace_frame::CameraControls { focus_xyz:None, orientation:None, orbit_delta:[0,0], zoom }.validate().unwrap();
            let records=crate::render::overlays::project_session_annotation_records(&graph_only,root.path(),palace_frame::FrameSize::new(256,256).unwrap(),controls).unwrap();
            let mut count=0;
            for p in records.iter().filter(|p|p.annotation_id==1) {
                let expected=match p.kind {newvolim_render::PortableAnnotationPrimitiveKind::Point=>TRACE_GRAPH_NODE_SCREEN_RADIUS,newvolim_render::PortableAnnotationPrimitiveKind::Segment=>TRACE_GRAPH_LINE_SCREEN_RADIUS,_=>continue};
                assert_eq!(p.radius,expected,"projected graph radius is a screen width, not a floor on a world width");count+=1;
            }
            assert!(count>0);
        }
    }
}
