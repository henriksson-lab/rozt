//! Detection markers and mask overlays in rendered 3D frames.
//!
//! Object tables (cFos-scale cell lists: 10^5–10^6 rows) are drawn as sphere-shaded screen-space
//! discs splatted on the CPU into a finished volume frame. Scene compositors use
//! [`overlay_marker_set`] so objects inside an opaque volume remain visible; the lower-level
//! depth-tested routines remain available for ordering markers and track segments against each
//! other. The same code runs on the server and in the browser, so both paths draw identical
//! markers.
//!
//! Positions are Palace-local physical coordinates in ZYX order: the level-zero voxel position
//! times the level-zero spacing, without the NGFF translation — exactly what the fitted camera
//! basis (`palace_frame::CameraRayBasis`, the plan's [`newvolim_protocol::RayCamera`]) projects. The ray
//! distance of a projection supplies the private marker depth buffer used to order overlapping
//! objects and track segments.

mod camera;
pub use camera::{MarkerProjection, ProjectionCamera};

mod composite;
pub use composite::{
    empty_frame, overlay_marker_set, overlay_marker_set_with_volume_depth,
    prepare_scene_overlay_fragments, splat_marker_set, SceneOverlayFragments, SceneOverlayPass,
    SceneOverlayPassKind, EMPTY_FRAME_RGBA,
};

mod math;
pub use math::{MAX_MARKER_RADIUS_PIXELS, MIN_MARKER_RADIUS_PIXELS};

mod marker;
pub use marker::splat_markers;

mod marker_model;
pub use marker_model::{MarkerLayerStats, MarkerPoint, MarkerSegment};

mod mask;
pub use mask::raycast_masks;
#[cfg(test)]
use mask::{mask_ray_hit, mask_shade};

mod mask_model;
pub use mask_model::MaskVolume;

mod set;
pub use set::MarkerSet;

mod segment;
pub use segment::splat_segments;
#[cfg(test)]
mod tests {
    use super::*;
    use set::MARKER_MAGIC_V1;

    #[test]
    fn stable_point_exports_are_the_canonical_raster_functions() {
        let public_marker = splat_markers as *const () as usize;
        let canonical_marker = super::marker::splat_markers as *const () as usize;
        let public_segment = splat_segments as *const () as usize;
        let canonical_segment = super::segment::splat_segments as *const () as usize;
        let public_masks = raycast_masks as *const () as usize;
        let canonical_masks = super::mask::raycast_masks as *const () as usize;
        assert_eq!(public_marker, canonical_marker);
        assert_eq!(public_segment, canonical_segment);
        assert_eq!(public_masks, canonical_masks);
    }

    fn camera() -> ProjectionCamera {
        // Looking down +Z (ZYX index 0) from z = -10, X to the right, Y up.
        ProjectionCamera {
            origin: [-10.0, 0.0, 0.0],
            forward: [1.0, 0.0, 0.0],
            right: [0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
            focal_scale: 0.5,
        }
    }

    #[test]
    fn placed_categorical_masks_points_and_wire_roundtrip_agree() {
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [2, 1, 1],
            occupied_min_xyz: [0; 3],
            occupied_max_xyz: [2, 1, 1],
            voxel_size_xyz: [2., 3., 5.],
            occupancy: Vec::new().into(),
            palette_indices: vec![1, 2].into(),
            palette: vec![[255, 0, 0, 255], [0, 0, 255, 255]].into(),
            rgba: [255; 4],
            shaded: true,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let pose = newvolim_protocol::RigidPlacement::new([0.5; 4], [7., 8., 9.]).unwrap();
        let native = MarkerSet {
            points: vec![MarkerPoint {
                position_zyx: [2.5, 1.5, 1.],
                radius_world: 1.,
                radius_pixels: 1.,
                rgba: [255; 4],
            }],
            masks: vec![mask.clone()],
            ..MarkerSet::default()
        };
        let placed = native.placed_by(pose).unwrap();
        let red = pose.transform_point([1., 1.5, 2.5]);
        let blue = pose.transform_point([3., 1.5, 2.5]);
        assert_eq!(placed.masks[0].sample_scene_rgba(red), [255, 0, 0, 255]);
        assert_eq!(placed.masks[0].sample_scene_rgba(blue), [0, 0, 255, 255]);
        assert_eq!(placed.masks[0].sample_scene_rgba([f64::NAN; 3]), [0; 4]);
        assert_eq!(
            placed.points[0].position_zyx,
            [red[2] as f32, red[1] as f32, red[0] as f32]
        );
        let origin = pose.transform_point([-2., 1.5, 2.5]);
        let direction = pose.rotate([1., 0., 0.]);
        let hit = mask_ray_hit(
            &placed.masks[0],
            [origin[2] as f32, origin[1] as f32, origin[0] as f32],
            [
                direction[2] as f32,
                direction[1] as f32,
                direction[0] as f32,
            ],
        )
        .unwrap();
        assert_eq!(hit.1, [0, 0, 0]);
        assert!((hit.0 - 2.).abs() < 0.001);
        assert_eq!(MarkerSet::decode(&placed.encode()).unwrap(), placed);
        assert_eq!(native.masks[0], mask);
    }

    #[test]
    fn cloning_a_marker_set_shares_large_mask_payloads() {
        let indices: std::sync::Arc<[u32]> = vec![1; 1024 * 1024].into();
        let set = MarkerSet {
            masks: vec![MaskVolume {
                cache_id: 7,
                placement: newvolim_protocol::RigidPlacement::IDENTITY,
                dimensions_xyz: [1024, 1024, 1],
                occupied_min_xyz: [0; 3],
                occupied_max_xyz: [1024, 1024, 1],
                voxel_size_xyz: [1.; 3],
                occupancy: Vec::new().into(),
                palette_indices: indices.clone(),
                palette: vec![[255; 4]].into(),
                rgba: [255; 4],
                shaded: false,
                surface_only: false,
                exclude_volume_boundary: false,
            }],
            ..MarkerSet::default()
        };
        let cloned = set.clone();
        assert!(std::sync::Arc::ptr_eq(
            &set.masks[0].palette_indices,
            &cloned.masks[0].palette_indices,
        ));
        assert_eq!(std::sync::Arc::strong_count(&indices), 3);
    }

    #[test]
    fn projection_matches_the_fitted_camera_convention() {
        let projection = camera().project([0.0, 0.0, 0.0], 64, 32).unwrap();
        assert_eq!(projection.pixel, [31.5, 15.5]);
        assert_eq!(projection.ray_distance, 10.0);
        assert!(camera().project([-20.0, 0.0, 0.0], 64, 32).is_none());
        // Up is screen-up: a positive Y lands on a smaller row.
        let above = camera().project([0.0, 1.0, 0.0], 64, 32).unwrap();
        assert!(above.pixel[1] < 15.5);
    }

    #[test]
    fn selected_mask_is_raycast_as_a_voxel_volume_and_honours_boundary_mode() {
        let camera = ProjectionCamera {
            origin: [-10.0, 2.0, 2.0],
            ..camera()
        };
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [4, 4, 2],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [4, 4, 2],
            voxel_size_xyz: [1.0; 3],
            occupancy: vec![0xff; 4].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [200, 20, 10, 255],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let (mut rgba, mut depth) = empty_frame(32, 32);
        assert!(
            raycast_masks(&mut rgba, &mut depth, 32, 32, &camera, &[mask.clone()]).unwrap() > 0
        );
        let centre = (16 * 32 + 16) * 4;
        assert_eq!(&rgba[centre..centre + 4], &[200, 20, 10, 255]);
        assert!(depth[16 * 32 + 16].is_finite());
        assert_eq!(&rgba[..4], &EMPTY_FRAME_RGBA);

        let (mut rgba, mut depth) = empty_frame(32, 32);
        let clipped = MaskVolume {
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            surface_only: true,
            exclude_volume_boundary: true,
            ..mask
        };
        assert_eq!(
            raycast_masks(&mut rgba, &mut depth, 32, 32, &camera, &[clipped]).unwrap(),
            0,
            "a mask filling the complete acquired extent has no internal boundary"
        );
    }

    #[test]
    fn selected_mask_shading_is_two_sided() {
        let ray = [1.0, 0.0, 0.0];
        let toward_camera = [-1.0, 0.0, 0.0];
        let away_from_camera = [1.0, 0.0, 0.0];
        assert_eq!(
            mask_shade(toward_camera, ray),
            mask_shade(away_from_camera, ray),
            "a mask boundary must shade identically when its normal is reversed"
        );
        assert_eq!(mask_shade(toward_camera, ray), 1.0);
        assert_eq!(mask_shade([0.0, 1.0, 0.0], ray), 0.28);
    }

    #[test]
    fn selected_mask_composites_in_front_of_or_through_the_image_volume() {
        let camera = ProjectionCamera {
            origin: [-10.0, 2.0, 2.0],
            ..camera()
        };
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [4, 4, 2],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [4, 4, 2],
            voxel_size_xyz: [1.0; 3],
            occupancy: vec![0xff; 4].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [200, 20, 10, 255],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let set = MarkerSet {
            masks: vec![mask],
            ..Default::default()
        };
        let pixels = 32 * 32;
        let centre = (16 * 32 + 16) * 4;

        let mut opaque = vec![20_u8, 40, 60, 255].repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut opaque,
            &vec![5.0; pixels],
            32,
            32,
            &camera,
            &set,
        )
        .unwrap();
        assert_eq!(
            &opaque[centre..centre + 4],
            &[20, 40, 60, 255],
            "an opaque image volume in front occludes the selected mask"
        );

        let mut transparent = vec![20_u8, 40, 60, 128].repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut transparent,
            &vec![5.0; pixels],
            32,
            32,
            &camera,
            &set,
        )
        .unwrap();
        assert!(transparent[centre] > 20 && transparent[centre] < 200);

        let mut behind = vec![20_u8, 40, 60, 255].repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut behind,
            &vec![20.0; pixels],
            32,
            32,
            &camera,
            &set,
        )
        .unwrap();
        assert_eq!(&behind[centre..centre + 4], &[200, 20, 10, 255]);
    }

    #[test]
    fn masks_and_objects_share_ray_distance_order() {
        let camera = ProjectionCamera {
            origin: [-10.0, 2.0, 2.0],
            ..camera()
        };
        let mask = MaskVolume {
            cache_id: 0,
            placement: newvolim_protocol::RigidPlacement::IDENTITY,
            dimensions_xyz: [4, 4, 2],
            occupied_min_xyz: [0, 0, 0],
            occupied_max_xyz: [4, 4, 2],
            voxel_size_xyz: [1.0; 3],
            occupancy: vec![0xff; 4].into(),
            palette_indices: Vec::new().into(),
            palette: Vec::new().into(),
            rgba: [220, 20, 10, 255],
            shaded: false,
            surface_only: false,
            exclude_volume_boundary: false,
        };
        let marker = |z, color| MarkerPoint {
            position_zyx: [z, 2.0, 2.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: color,
        };
        let pixels = 32 * 32;
        let centre = (16 * 32 + 16) * 4;
        let mut rgba = EMPTY_FRAME_RGBA.repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut rgba,
            &vec![f32::INFINITY; pixels],
            32,
            32,
            &camera,
            &MarkerSet {
                points: vec![marker(5.0, [0, 255, 0, 255])],
                masks: vec![mask.clone()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(&rgba[centre..centre + 4], &[220, 20, 10, 255]);

        let mut rgba = EMPTY_FRAME_RGBA.repeat(pixels);
        overlay_marker_set_with_volume_depth(
            &mut rgba,
            &vec![f32::INFINITY; pixels],
            32,
            32,
            &camera,
            &MarkerSet {
                points: vec![marker(-5.0, [0, 255, 0, 255])],
                masks: vec![mask],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rgba[centre], 0);
        assert!(rgba[centre + 1] > 240);
        assert_eq!(&rgba[centre + 2..centre + 4], &[0, 255]);
    }

    #[test]
    fn splat_respects_volume_depth_and_marker_order() {
        let (width, height) = (32_u32, 32_u32);
        let (mut rgba, mut depth) = empty_frame(width, height);
        let near = MarkerPoint {
            position_zyx: [0.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [255, 0, 0, 255],
        };
        let far = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_pixels: 6.0,
            rgba: [0, 255, 0, 255],
            ..near
        };
        // Far drawn first, then near overwrites the centre.
        let drawn = splat_markers(
            &mut rgba,
            &mut depth,
            width,
            height,
            &camera(),
            &[far, near],
        )
        .unwrap();
        assert_eq!(drawn, 2);
        let centre = (16 * 32 + 16) * 4;
        assert!(
            rgba[centre] > 0 && rgba[centre + 1] == 0,
            "near marker wins at the centre"
        );
        // Far's rim, beyond near's radius, stays green.
        let rim = (16 * 32 + 21) * 4;
        assert!(rgba[rim + 1] > 0);
        // Reversed order: the z-buffer gives the same picture.
        let (mut rgba2, mut depth2) = empty_frame(width, height);
        splat_markers(
            &mut rgba2,
            &mut depth2,
            width,
            height,
            &camera(),
            &[near, far],
        )
        .unwrap();
        assert_eq!(rgba, rgba2);

        // An opaque volume surface in front of both hides them.
        let (mut rgba3, _) = empty_frame(width, height);
        let mut wall = vec![5.0_f32; (width * height) as usize];
        let drawn = splat_markers(
            &mut rgba3,
            &mut wall,
            width,
            height,
            &camera(),
            &[near, far],
        )
        .unwrap();
        assert_eq!(drawn, 0);
        assert!(rgba3.chunks(4).all(|pixel| pixel == EMPTY_FRAME_RGBA));
    }

    #[test]
    fn scene_overlay_draws_objects_over_an_opaque_volume_and_orders_them_by_depth() {
        let (width, height) = (32_u32, 32_u32);
        let mut rgba = [12, 34, 56, 255].repeat((width * height) as usize);
        let near = MarkerPoint {
            position_zyx: [0.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 3.0,
            rgba: [255, 0, 0, 255],
        };
        let far = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_pixels: 6.0,
            rgba: [0, 255, 0, 255],
            ..near
        };
        let set = MarkerSet {
            points: vec![far, near],
            ..MarkerSet::default()
        };

        assert_eq!(
            overlay_marker_set(&mut rgba, width, height, &camera(), &set).unwrap(),
            2
        );
        let centre = (16 * 32 + 16) * 4;
        assert!(rgba[centre] > 0 && rgba[centre + 1] == 0);
        let rim = (16 * 32 + 21) * 4;
        assert!(rgba[rim + 1] > 0);
    }

    #[test]
    fn world_radius_scales_with_distance_and_tiny_markers_light_a_pixel() {
        let cam = camera();
        let (width, height) = (64_u32, 64_u32);
        let count = |position: f32, radius_world: f32| {
            let (mut rgba, mut depth) = empty_frame(width, height);
            splat_markers(
                &mut rgba,
                &mut depth,
                width,
                height,
                &cam,
                &[MarkerPoint {
                    position_zyx: [position, 0.0, 0.0],
                    radius_world,
                    radius_pixels: 0.0,
                    rgba: [9, 9, 9, 255],
                }],
            )
            .unwrap();
            depth.iter().filter(|value| value.is_finite()).count()
        };
        assert!(count(0.0, 0.5) > count(20.0, 0.5));
        assert!((1..=4).contains(&count(1000.0, 0.001)));
    }

    #[test]
    fn marker_sets_round_trip_and_reject_truncation() {
        let set = MarkerSet {
            layers: vec![MarkerLayerStats {
                total: 500_000,
                shown: 2,
            }],
            points: vec![
                MarkerPoint {
                    position_zyx: [1.0, 2.0, 3.0],
                    radius_world: 1.5,
                    radius_pixels: 1.0,
                    rgba: [1, 2, 3, 4],
                },
                MarkerPoint {
                    position_zyx: [4.0, 5.0, 6.5],
                    radius_world: 0.0,
                    radius_pixels: 4.0,
                    rgba: [5, 6, 7, 255],
                },
            ],
            segments: vec![MarkerSegment {
                from_zyx: [1.0, 2.0, 3.0],
                to_zyx: [4.0, 5.0, 6.5],
                width_pixels: 2.0,
                rgba: [9, 8, 7, 200],
            }],
            masks: vec![
                MaskVolume {
                    cache_id: 0,
                    placement: newvolim_protocol::RigidPlacement::IDENTITY,
                    dimensions_xyz: [2, 2, 1],
                    occupied_min_xyz: [0, 0, 0],
                    occupied_max_xyz: [2, 2, 1],
                    voxel_size_xyz: [1.0, 2.0, 3.0],
                    occupancy: vec![0b0000_1001].into(),
                    palette_indices: Vec::new().into(),
                    palette: Vec::new().into(),
                    rgba: [10, 20, 30, 200],
                    shaded: true,
                    surface_only: true,
                    exclude_volume_boundary: false,
                },
                MaskVolume {
                    cache_id: 0,
                    placement: newvolim_protocol::RigidPlacement::IDENTITY,
                    dimensions_xyz: [8, 1, 1],
                    occupied_min_xyz: [2, 0, 0],
                    occupied_max_xyz: [8, 1, 1],
                    voxel_size_xyz: [1.0; 3],
                    occupancy: Vec::new().into(),
                    palette_indices: vec![0, 0, 1, 1, 1, 1, 2, 2].into(),
                    palette: vec![[255, 0, 0, 220], [0, 255, 0, 220]].into(),
                    rgba: [255, 255, 255, 220],
                    shaded: false,
                    surface_only: false,
                    exclude_volume_boundary: false,
                },
            ],
        };
        let bytes = set.encode();
        assert_eq!(MarkerSet::decode(&bytes).unwrap(), set);
        assert!(MarkerSet::decode(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(set.total(), 500_000);
        assert_eq!(set.shown(), 2);
    }

    #[test]
    fn version_one_marker_sets_still_decode() {
        let set = MarkerSet {
            layers: vec![MarkerLayerStats { total: 1, shown: 1 }],
            points: vec![MarkerPoint {
                position_zyx: [1.0, 2.0, 3.0],
                radius_world: 0.0,
                radius_pixels: 2.0,
                rgba: [1, 2, 3, 255],
            }],
            segments: Vec::new(),
            masks: Vec::new(),
        };
        let mut bytes = set.encode();
        bytes[..8].copy_from_slice(MARKER_MAGIC_V1);
        bytes.drain(16..24);
        assert_eq!(MarkerSet::decode(&bytes).unwrap(), set);
    }

    #[test]
    fn segments_are_depth_tested_blended_and_clipped_at_the_camera() {
        let (width, height) = (32_u32, 32_u32);
        let across = MarkerSegment {
            from_zyx: [0.0, 0.0, -3.0],
            to_zyx: [0.0, 0.0, 3.0],
            width_pixels: 2.0,
            rgba: [0, 0, 255, 255],
        };
        let (mut rgba, mut depth) = empty_frame(width, height);
        assert_eq!(
            splat_segments(&mut rgba, &mut depth, width, height, &camera(), &[across]).unwrap(),
            1
        );
        // A horizontal line through the centre row, exact depth 10 in the middle.
        let centre = 16 * 32 + 16;
        assert_eq!(rgba[centre * 4 + 2], 255);
        assert!((depth[centre] - 10.0).abs() < 0.05);
        assert_eq!(
            rgba[(4 * 32 + 16) * 4 + 2],
            0,
            "rows far from the line stay empty"
        );

        // A marker behind the line does not cover it.
        let behind = MarkerPoint {
            position_zyx: [5.0, 0.0, 0.0],
            radius_world: 0.0,
            radius_pixels: 4.0,
            rgba: [255, 0, 0, 255],
        };
        let set = MarkerSet {
            layers: Vec::new(),
            points: vec![behind],
            segments: vec![across],
            masks: Vec::new(),
        };
        let (mut rgba2, mut depth2) = empty_frame(width, height);
        splat_marker_set(&mut rgba2, &mut depth2, width, height, &camera(), &set).unwrap();
        assert_eq!(rgba2[centre * 4 + 2], 255);
        assert_eq!(rgba2[centre * 4], 0);

        // Half alpha over an empty frame gives half the colour.
        let faded = MarkerSegment {
            rgba: [0, 0, 200, 128],
            ..across
        };
        let (mut rgba3, mut depth3) = empty_frame(width, height);
        splat_segments(&mut rgba3, &mut depth3, width, height, &camera(), &[faded]).unwrap();
        assert!((99..=101).contains(&rgba3[centre * 4 + 2]));

        // Behind the camera: nothing; crossing it: only the front part.
        let hidden = MarkerSegment {
            from_zyx: [-20.0, 0.0, -1.0],
            to_zyx: [-15.0, 0.0, 1.0],
            ..across
        };
        let crossing = MarkerSegment {
            from_zyx: [-20.0, 0.0, 0.0],
            to_zyx: [0.0, 0.0, 0.0],
            ..across
        };
        let (mut rgba4, mut depth4) = empty_frame(width, height);
        assert_eq!(
            splat_segments(&mut rgba4, &mut depth4, width, height, &camera(), &[hidden]).unwrap(),
            0
        );
        splat_segments(
            &mut rgba4,
            &mut depth4,
            width,
            height,
            &camera(),
            &[crossing],
        )
        .unwrap();
        assert!(depth4.iter().all(|d| !d.is_finite() || *d > 0.0));
    }
}
