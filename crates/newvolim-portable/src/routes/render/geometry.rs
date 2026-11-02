/// The physical box of `dimensions` voxels of a layer level starting at local voxel origin
/// `origin`, in the **voxel-centred** convention: voxel `i` sits at `translation + i × scale` —
/// NGFF's and Palace's rule, and the one annotations are placed with — and occupies half a
/// voxel either side, so the box runs from `origin - 0.5` to `origin + dimensions - 0.5` voxels.
/// A renderer sampling `floor((p - minimum) / (maximum - minimum) × dimensions)` over this box
/// therefore reads the nearest voxel, and an annotation at voxel `i` is drawn where voxel `i`
/// is painted. The desktop used a corner-based box before, which put the two half a voxel apart.
pub fn layer_world_box(
    transform: newvolim_scene::LayerTransform,
    origin: [u64; 3],
    dimensions: [u32; 3],
) -> ([f32; 3], [f32; 3]) {
    let low = origin.map(|v| v as f64 - 0.5);
    let high = std::array::from_fn(|d| origin[d] as f64 + f64::from(dimensions[d]) - 0.5);
    let [lo, hi] = transform.voxel_bounds_to_world(low, high);
    (lo.map(|v| v as f32), hi.map(|v| v as f32))
}

/// A channel's scalar pages remain in their authored physical box. Scene bounds
/// use layer_world_box; sampling uses this unplaced box plus an inverse rigid map.
pub(in crate::routes) fn source_layer_world_box(
    mut transform: newvolim_scene::LayerTransform,
    origin: [u64; 3],
    dimensions: [u32; 3],
) -> ([f32; 3], [f32; 3]) {
    transform.placement = newvolim_scene::RigidPlacement::IDENTITY;
    layer_world_box(transform, origin, dimensions)
}

pub(in crate::routes) fn scene_to_source_rows(
    transform: newvolim_scene::LayerTransform,
) -> Result<[[f32; 4]; 3], String> {
    let inverse = transform.placement.inverse()?;
    let matrix = inverse.rotation_matrix();
    let rows = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            if j < 3 {
                matrix[i][j] as f32
            } else {
                inverse.translation_xyz[i] as f32
            }
        })
    });
    if rows.iter().flatten().any(|v| !v.is_finite()) {
        return Err("image placement exceeds renderer coordinate range".into());
    }
    Ok(rows)
}
