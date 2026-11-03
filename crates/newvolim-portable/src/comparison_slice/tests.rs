// rust-refactor: test-only
use super::*;
#[test]
fn oblique_instance_sampling_reuses_native_chunks_with_reference_hidden() {
    let fixture = tempfile::tempdir().unwrap();
    let reference = fixture.path().join("reference.zarr");
    let moving = fixture.path().join("moving.zarr");
    crate::session::write_placement_test_store(&reference, 1, 3, [1., 2., 3.]);
    crate::session::write_placement_test_store(&moving, 1, 2, [1., 2., 3.]);
    let mut session = LocalSession::default();
    session.open_local_omezarr(&reference).unwrap();
    session.prepare_default_portable_image_layer().unwrap();
    session
        .bind_image_layer_identity(newvolim_scene::LayerId(0), "reference", "reference-r1")
        .unwrap();
    let id = session
        .add_portable_image_layer_instance(
            &moving,
            "moving".into(),
            "moving-r1".into(),
            "comparison".into(),
        )
        .unwrap();
    let mut channel = session
        .local_layer_render_requests(LayerRenderLimits::new(4, 4))
        .unwrap()
        .into_iter()
        .find(|r| r.layer.layer_id == id)
        .unwrap()
        .layer
        .channels[0]
        .state
        .clone();
    channel.color_srgb = [0, 255, 0];
    channel.window = newvolim_scene::ChannelWindow::new(0., 4000.).unwrap();
    session.set_channel_state(id, 0, channel).unwrap();
    session
        .set_layer_visible(newvolim_scene::LayerId(0), false)
        .unwrap();
    let angle = std::f64::consts::FRAC_PI_8;
    let pose =
        newvolim_scene::RigidPlacement::new([angle.sin(), 0., 0., angle.cos()], [10., 20., 30.])
            .unwrap();
    session.set_image_layer_placement(id, pose).unwrap();
    let transform = session.portable_layer_level_transform(id, 0).unwrap();
    let point = transform.voxel_to_world([2.5, 2.25, 2.]);
    let grid = PhysicalSliceGrid {
        origin: point,
        horizontal: [0.1, 0., 0.],
        vertical: [0., 0.1, 0.],
        size: [1, 1],
    };
    // The analytic source is 1000+200*x, so x=2.5 gives 1500/4000 opacity.
    assert_eq!(render(&session, grid, &[]).unwrap(), [0, 255, 0, 96]);
    let before = session.chunk_cache_stats();
    let mut shifted = pose;
    shifted.translation_xyz[0] += 0.25;
    session.set_image_layer_placement(id, shifted).unwrap();
    let mut grid = grid;
    grid.origin[0] += 0.25;
    assert_eq!(render(&session, grid, &[]).unwrap(), [0, 255, 0, 96]);
    let after = session.chunk_cache_stats();
    assert_eq!(
        before.1, after.1,
        "placement must not invalidate source chunks"
    );
    assert!(after.0 > before.0);
    assert_eq!(
        session.layer_channels()[0].transform.placement,
        newvolim_scene::RigidPlacement::IDENTITY.into()
    );
}

#[test]
fn physical_plane_uses_world_vectors_and_bounded_storage() {
    let grid = PhysicalSliceGrid {
        origin: [10., 20., 30.],
        horizontal: [0., 2., 0.],
        vertical: [0., 0., 3.],
        size: [2, 2],
    };
    assert_eq!(grid.point(3), [10., 22., 33.]);
    assert_eq!(grid.pixels().unwrap(), 4);
    assert!(PhysicalSliceGrid {
        size: [4096, 4096],
        ..grid
    }
    .pixels()
    .is_err());
}
#[test]
fn trilinear_weights_cover_anisotropic_voxel_centres() {
    let samples = Plan::corners([0.25, 0.5, 0.75], [2, 2, 2]);
    assert!((samples.iter().map(|p| p.1).sum::<f64>() - 1.).abs() < 1e-12);
    let linear = samples
        .iter()
        .map(|(p, w)| w * (p[0] as f64 + 10. * p[1] as f64 + 100. * p[2] as f64))
        .sum::<f64>();
    assert!((linear - 80.25).abs() < 1e-12);
}
