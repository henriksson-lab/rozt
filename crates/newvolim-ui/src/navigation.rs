//! Typed voxel navigation conversions shared by viewer surfaces.

use newvolim_protocol::Xyz;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoxelFocus(pub Xyz<f64>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VoxelIndex(pub Xyz<u32>);

impl VoxelIndex {
    pub fn clamped(value: [u32; 3], shape: [u32; 3]) -> Self {
        Self(Xyz::from_fn(|axis| {
            value[axis.index()].min(shape[axis.index()].saturating_sub(1))
        }))
    }

    pub fn center(self) -> VoxelFocus {
        VoxelFocus(Xyz::from_fn(|axis| f64::from(self.0[axis]) + 0.5))
    }

    pub fn into_array(self) -> [u32; 3] {
        self.0.into_array()
    }
}

impl VoxelFocus {
    pub fn clamped(value: [f64; 3], shape: [u32; 3]) -> Self {
        Self(Xyz::from_fn(|axis| {
            value[axis.index()].clamp(0.0, f64::from(shape[axis.index()].max(1)))
        }))
    }

    pub fn containing_voxel(self, shape: [u32; 3]) -> VoxelIndex {
        VoxelIndex(Xyz::from_fn(|axis| {
            (self.0[axis].floor().max(0.0) as u32).min(shape[axis.index()].saturating_sub(1))
        }))
    }

    pub fn into_array(self) -> [f64; 3] {
        self.0.into_array()
    }
}


/// Where "Go to" an image puts the viewers: the crosshair (clamped into the reference image), the
/// 2D camera offset that centres every pane on the image even where it lies beside the reference
/// image, the 2D zoom per plane (kept unless the image would not fit, then reduced just enough),
/// and the 3D target and zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GoToPlan {
    pub focus: [f64; 3],
    pub camera_offset: [f64; 3],
    pub zoom_2d: newvolim_protocol::PerPlane<f64>,
    pub volume_focus: [f64; 3],
    pub volume_zoom: f32,
}

/// Share of a pane (2D) or of the 3D view the image may fill after "Go to" zooms out.
pub const GO_TO_FILL: f64 = 0.9;

/// Bounds of an image's level-0 voxel box (`shape_xyz`, corner-based) in the reference image's
/// voxel coordinates, through both layers' full transforms (rigid placements included).
pub fn image_bounds_in_reference(
    image: newvolim_protocol::LayerTransformValue,
    shape_xyz: [u32; 3],
    reference: newvolim_protocol::LayerTransformValue,
) -> [[f64; 3]; 2] {
    box_bounds(
        [[0.0; 3], shape_xyz.map(|n| f64::from(n.max(1)))],
        |voxel| reference.world_to_voxel(image.voxel_to_world(voxel)),
    )
}

/// Axis-aligned bounds of the eight corners of `voxel_box` after `map`.
pub fn box_bounds(voxel_box: [[f64; 3]; 2], map: impl Fn([f64; 3]) -> [f64; 3]) -> [[f64; 3]; 2] {
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    for corner in 0..8 {
        let point = map(std::array::from_fn(|axis| voxel_box[usize::from(corner & (1 << axis) != 0)][axis]));
        for axis in 0..3 {
            low[axis] = low[axis].min(point[axis]);
            high[axis] = high[axis].max(point[axis]);
        }
    }
    [low, high]
}

/// The voxel box (of the plan's level) of the chunks that exist on disk, over all channels: the
/// tissue of a sparse image padded to a common grid, at chunk resolution. `None` when the server
/// does not know which chunks exist, or none does.
///
/// A coarse level's `voxel_to_world` maps voxel indices to the centres of their level-0 footprints
/// (level-0 voxel `i` at `i`), so with `level0_xyz` the box is shifted by `(s - 1) / 2s` voxels
/// (downsampling `s`) to put its faces on the level-0 voxel corners.
pub fn occupied_voxel_box(layer: &newvolim_protocol::SourcePlanLayer, level0_xyz: [u32; 3]) -> Option<[[f64; 3]; 2]> {
    let occupancy = layer.occupancy.as_ref()?;
    let mut chunks: Option<[[u32; 3]; 2]> = None;
    for bounds in occupancy.channels.iter().filter_map(|channel| channel.bounds) {
        chunks = Some(match chunks {
            None => bounds,
            Some([low, high]) => [
                std::array::from_fn(|axis| low[axis].min(bounds[0][axis])),
                std::array::from_fn(|axis| high[axis].max(bounds[1][axis])),
            ],
        });
    }
    let [low, high] = chunks?;
    let chunk = layer.chunk_shape_xyz;
    let size = layer.dimensions_xyz;
    let shift: [f64; 3] = std::array::from_fn(|axis| {
        let s = f64::from(level0_xyz[axis].max(1)) / f64::from(size[axis].max(1));
        (s - 1.0) / (2.0 * s)
    });
    Some([
        std::array::from_fn(|axis| f64::from(low[axis] * chunk[axis]) - shift[axis]),
        std::array::from_fn(|axis| f64::from(((high[axis] + 1) * chunk[axis]).min(size[axis])) - shift[axis]),
    ])
}

/// Plan "Go to" for an image whose bounds (reference voxels) are `bounds`.
///
/// A 2D pane at zoom `z` shows at least `shape / z` reference voxels along both of its axes
/// (zoom 1 fits the whole reference image whatever the pane's aspect), so `z <= shape / extent`
/// fits the image without knowing pane sizes. The 3D view shows `zoom * longest physical extent`
/// across its short side.
pub fn plan_go_to(
    bounds: [[f64; 3]; 2],
    shape_xyz: [u32; 3],
    spacing_xyz: [f64; 3],
    zoom_2d: newvolim_protocol::PerPlane<f64>,
    volume_zoom: f32,
) -> Option<GoToPlan> {
    let centre: [f64; 3] = std::array::from_fn(|axis| 0.5 * (bounds[0][axis] + bounds[1][axis]));
    if !centre.iter().all(|value| value.is_finite()) {
        return None;
    }
    let focus = VoxelFocus::clamped(centre, shape_xyz).into_array();
    let camera_offset = std::array::from_fn(|axis| centre[axis] - focus[axis]);
    let extent: [f64; 3] = std::array::from_fn(|axis| (bounds[1][axis] - bounds[0][axis]).max(0.0));
    let zoom_2d = newvolim_protocol::PerPlane::from_fn(|plane| {
        let (h, v, _) = plane.axes();
        let current = *zoom_2d.get(plane);
        let fits = [h, v]
            .into_iter()
            .filter(|&axis| extent[axis] > 0.0)
            .map(|axis| GO_TO_FILL * f64::from(shape_xyz[axis].max(1)) / extent[axis])
            .fold(f64::INFINITY, f64::min);
        current.min(fits)
    });
    let physical = |axis: usize, voxels: f64| voxels * spacing_xyz[axis].max(f64::EPSILON);
    let longest = (0..3)
        .map(|axis| physical(axis, f64::from(shape_xyz[axis].max(1))))
        .fold(0.0_f64, f64::max);
    let diagonal = (0..3).map(|axis| physical(axis, extent[axis]).powi(2)).sum::<f64>().sqrt();
    let needed = (diagonal / (GO_TO_FILL * longest)) as f32;
    let volume_zoom = if needed.is_finite() { volume_zoom.max(needed) } else { volume_zoom };
    Some(GoToPlan { focus, camera_offset, zoom_2d, volume_focus: centre, volume_zoom })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transform(translation: [f64; 3], placement: newvolim_protocol::RigidPlacement) -> newvolim_protocol::LayerTransformValue {
        newvolim_protocol::LayerTransformValue { scale: [2.0, 2.0, 4.0], translation, placement }
    }

    #[test]
    fn go_to_centres_a_placed_image_beside_the_reference_and_zooms_out_only_when_needed() {
        use newvolim_protocol::{OrthogonalPlane as Plane, PerPlane, RigidPlacement};
        let reference = transform([0.0; 3], RigidPlacement::IDENTITY);
        // A 50x20x10 piece, turned 90 degrees about z and placed beside the 100x100x50 reference.
        let quarter = std::f64::consts::FRAC_PI_4;
        let placement = RigidPlacement::new([0.0, 0.0, quarter.sin(), quarter.cos()], [400.0, 0.0, 0.0]).unwrap();
        let image = transform([0.0; 3], placement);
        let bounds = image_bounds_in_reference(image, [50, 20, 10], reference);
        // Rotated: x spans 20 voxels (40 um / 2) left of 400 um, y spans 50 voxels.
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(bounds[0][0], 180.0) && close(bounds[1][0], 200.0), "{bounds:?}");
        assert!(close(bounds[0][1], 0.0) && close(bounds[1][1], 50.0), "{bounds:?}");
        assert!(close(bounds[0][2], 0.0) && close(bounds[1][2], 10.0), "{bounds:?}");

        let zoom = PerPlane { xy: 4.0, xz: 0.5, yz: 1.0 };
        let plan = plan_go_to(bounds, [100, 100, 50], [2.0, 2.0, 4.0], zoom, 1.0).unwrap();
        // The crosshair stays inside the reference; the cameras reach the image's centre.
        assert_eq!(plan.focus, [100.0, 25.0, 5.0]);
        assert_eq!(plan.camera_offset, [90.0, 0.0, 0.0]);
        assert_eq!(plan.volume_focus, [190.0, 25.0, 5.0]);
        // XY at 4x would show 25 voxels of y: zoom out to 0.9 * 100 / 50; XZ is already wide.
        assert!(close(*plan.zoom_2d.get(Plane::Xy), 1.8));
        assert_eq!(*plan.zoom_2d.get(Plane::Xz), 0.5);
        assert_eq!(*plan.zoom_2d.get(Plane::Yz), 1.0);
        // A small image keeps the 3D zoom; a large one widens it.
        assert_eq!(plan.volume_zoom, 1.0);
        let wide = plan_go_to([[0.0; 3], [400.0, 100.0, 50.0]], [100, 100, 50], [2.0, 2.0, 4.0], zoom, 1.0).unwrap();
        assert!(wide.volume_zoom > 4.0 && wide.volume_zoom < 5.0, "{}", wide.volume_zoom);
        // A sparse image padded to a common grid: only its data chunks count.
        let channel = |bounds| newvolim_protocol::ChannelChunkOccupancy { source_index: 0, present: Vec::new(), bounds };
        let mut layer: newvolim_protocol::SourcePlanLayer = serde_json::from_value(serde_json::json!({
            "layerId": 3, "source": {"datasetId": "ds_0000000000000000000000000000000000000000000000000000000000000000",
                "publication": 1,
                "sourceRevision": "r", "layerInstance": "p", "timepoint": 0},
            "scalarEncoding": 0, "level": 2, "dimensionsXyz": [80, 118, 436], "chunkShapeXyz": [128, 128, 32], "channels": []
        })).unwrap();
        assert_eq!(occupied_voxel_box(&layer, [320, 472, 1744]), None);
        layer.occupancy = Some(newvolim_protocol::SourceChunkOccupancy {
            counts_xyz: [1, 1, 14],
            channels: vec![channel(Some([[0, 0, 12], [0, 0, 13]])), channel(None), channel(Some([[0, 0, 11], [0, 0, 12]]))],
        });
        // Level 2 of a 320 x 472 x 1744 grid: faces 0.375 level-2 voxels before the chunk edges.
        assert_eq!(occupied_voxel_box(&layer, [320, 472, 1744]), Some([[-0.375, -0.375, 351.625], [79.625, 117.625, 435.625]]));
        // Every pane of every plane fits the image after the plan (zoom <= 0.9 shape / extent).
        for (plane, value) in wide.zoom_2d.iter() {
            let (h, v, _) = plane.axes();
            for axis in [h, v] {
                let shape = [100.0, 100.0, 50.0][axis];
                let extent = [400.0, 100.0, 50.0][axis];
                assert!(shape / value >= extent, "{plane:?} axis {axis}");
            }
        }
    }

    #[test]
    fn index_center_and_containing_voxel_are_inverse() {
        let shape = [10, 20, 30];
        let index = VoxelIndex::clamped([12, 3, 4], shape);
        assert_eq!(index.into_array(), [9, 3, 4]);
        assert_eq!(index.center().containing_voxel(shape), index);
    }
}
