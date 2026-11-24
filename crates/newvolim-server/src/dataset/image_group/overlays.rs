use crate::features::store::FeatureStore;
use newvolim_portable::session::LocalSession;
use newvolim_residency::points::MarkerSet;
use std::{collections::HashMap, path::PathBuf};

/// Keep source feature arrays/objects native. Only transient display geometry is transformed.
pub(crate) fn placed_instance_overlays(
    session: &LocalSession,
    features: &FeatureStore,
    roots: &HashMap<String, PathBuf>,
    requests: &[newvolim_protocol::ImageInstanceOverlays],
) -> Result<MarkerSet, String> {
    if requests.len() > newvolim_protocol::MAX_IMAGE_INSTANCES {
        return Err(format!(
            "at most {} image overlay recipes per frame",
            newvolim_protocol::MAX_IMAGE_INSTANCES
        ));
    }
    if requests.iter().map(|r| r.labels.len()).sum::<usize>() > 4 {
        return Err("at most four categorical label previews per comparison".into());
    }
    let layers = session.layer_channels();
    let reference = layers
        .iter()
        .find(|l| l.layer_id == 0)
        .ok_or("reference image is absent")?;
    let mut display = MarkerSet::default();
    for request in requests {
        let image = layers
            .iter()
            .find(|l| l.instance_id == request.instance_id)
            .ok_or("overlay image instance is absent")?;
        if image.source_revision != request.source_revision {
            return Err("overlay source revision changed".into());
        }
        if !image.visible {
            continue;
        }
        if request.objects.len() > 16 || request.labels.len() > 4 {
            return Err("image overlay recipe exceeds the display budget".into());
        }
        let image_root = PathBuf::from(&image.source_path);
        let root = roots.get(&image.dataset_id).unwrap_or(&image_root);
        let request_count = u32::try_from(requests.len().max(1))
            .map_err(|_| "image overlay count exceeds the wire contract")?;
        let budget = usize::try_from(newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET / request_count)
            .map_err(|_| "object marker budget exceeds this platform")?;
        let native = features.overlays().scene_markers(
            root,
            &request.objects,
            &request.labels,
            image.source_transform.scale,
            budget,
        )?;
        let shift = |t| newvolim_protocol::RigidPlacement::new([0., 0., 0., 1.], t);
        let placement = shift(image.source_transform.translation)?
            .then(request.placement)?
            .then(shift(reference.source_transform.translation.map(|x| -x))?)?;
        let placed = native.placed_by(placement)?;
        display.layers.extend(placed.layers);
        display.points.extend(placed.points);
        display.segments.extend(placed.segments);
        display.masks.extend(placed.masks);
    }
    Ok(display)
}
