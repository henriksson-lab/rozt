use newvolim_protocol::ScenePlan;
use palace_core::{data::Vector, dim::D3, gpu::PortableRayInterval};

/// A ray on the wire: origin, direction, near, far as `f32` bits.
pub const RAY_WORDS: usize = 8;

/// Rays as the server sends them: 8 `f32` bit patterns per pixel.
pub fn rays_from_words(words: &[u32]) -> Result<Vec<PortableRayInterval>, String> {
    if words.len() % RAY_WORDS != 0 {
        return Err(format!("{} ray words are not whole rays", words.len()));
    }
    words
        .chunks_exact(RAY_WORDS)
        .enumerate()
        .map(|(index, ray)| {
            let f = |at: usize| f32::from_bits(ray[at]);
            PortableRayInterval::new([f(0), f(1), f(2)], [f(3), f(4), f(5)], f(6), f(7))
                .ok_or_else(|| format!("ray {index} is not a unit interval"))
        })
        .collect()
}

pub fn ray_words(rays: &[PortableRayInterval]) -> Vec<u32> {
    rays.iter().flat_map(|ray| ray.words()).collect()
}

/// Expand the plan's fitted camera into the same clipped world rays as the server's demand route.
pub fn ray_words_for_plan(plan: &ScenePlan) -> Result<Vec<u32>, String> {
    let camera = &plan.camera;
    if plan.width == 0
        || plan.height == 0
        || !camera.focal_scale.is_finite()
        || camera
            .origin_zyx
            .iter()
            .chain(&camera.forward_zyx)
            .chain(&camera.right_zyx)
            .chain(&camera.up_zyx)
            .chain(&camera.minimum)
            .chain(&camera.maximum)
            .any(|value| !value.is_finite())
        || camera
            .translation_xyz
            .iter()
            .any(|value| !value.is_finite())
        || camera
            .minimum
            .iter()
            .zip(camera.maximum)
            .any(|(min, max)| *min >= max)
    {
        return Err("plan has an invalid ray camera".into());
    }
    let count = (plan.width as usize)
        .checked_mul(plan.height as usize)
        .and_then(|pixels| pixels.checked_mul(RAY_WORDS))
        .ok_or("plan ray count overflows usize")?;
    let forward: Vector<D3, f32> = camera.forward_zyx.into();
    let right: Vector<D3, f32> = camera.right_zyx.into();
    let up: Vector<D3, f32> = camera.up_zyx.into();
    let origin: [f32; 3] = std::array::from_fn(|axis| {
        (f64::from(camera.origin_zyx[2 - axis]) + camera.translation_xyz[axis]) as f32
    });
    let aspect = plan.width as f32 / plan.height as f32;
    let mut words = Vec::with_capacity(count);
    for y in 0..plan.height {
        let vertical = 1.0 - (2.0 * (y as f32 + 0.5) / plan.height as f32);
        for x in 0..plan.width {
            let horizontal = (2.0 * (x as f32 + 0.5) / plan.width as f32) - 1.0;
            let direction = (forward
                + right.scale(horizontal * aspect * camera.focal_scale)
                + up.scale(vertical * camera.focal_scale))
            .normalized();
            let direction_xyz = [direction[2], direction[1], direction[0]];
            let ray = PortableRayInterval::new(origin, direction_xyz, 0.0, f32::MAX)
                .ok_or("plan generated an invalid ray")?;
            let ray = ray
                .clipped_to_aabb(camera.minimum, camera.maximum)
                .or_else(|| PortableRayInterval::new(origin, direction_xyz, 0.0, 0.0))
                .ok_or("plan generated an invalid transparent ray")?;
            words.extend_from_slice(&ray.words());
        }
    }
    Ok(words)
}
