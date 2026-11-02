//! Typed bridge between server feature payloads and the renderer-neutral overlay registry.
//!
//! Catalogue overlay datasets are discovered by the catalogue service. This module handles the
//! different concern of loading scientific render payloads from an already selected dataset.

use newvolim_render::{
    planner::RenderIntent, CompositionSemantic, OverlayLoadContext, OverlayLoadFailure,
    OverlayRegistry,
};
use newvolim_residency::points::{MarkerPoint, MarkerSegment, MarkerSet, MaskVolume};

enum ScientificOverlayPayload {
    Points(Vec<MarkerPoint>),
    Segments(Vec<MarkerSegment>),
    Masks(Vec<MaskVolume>),
}

struct MarkerPayloadContext {
    points: Option<Vec<MarkerPoint>>,
    segments: Option<Vec<MarkerSegment>>,
    masks: Option<Vec<MaskVolume>>,
}

impl OverlayLoadContext for MarkerPayloadContext {
    type Payload = ScientificOverlayPayload;
    type Error = &'static str;

    fn load_projected_annotations(&mut self) -> Result<Self::Payload, Self::Error> {
        Err("projected annotations belong to the annotation session loader")
    }

    fn load_world_annotations(&mut self) -> Result<Self::Payload, Self::Error> {
        Err("world annotations belong to the annotation session loader")
    }

    fn load_marker_points(&mut self) -> Result<Self::Payload, Self::Error> {
        self.points
            .take()
            .map(ScientificOverlayPayload::Points)
            .ok_or("marker points were requested twice")
    }

    fn load_marker_segments(&mut self) -> Result<Self::Payload, Self::Error> {
        self.segments
            .take()
            .map(ScientificOverlayPayload::Segments)
            .ok_or("marker segments were requested twice")
    }

    fn load_mask_volumes(&mut self) -> Result<Self::Payload, Self::Error> {
        self.masks
            .take()
            .map(ScientificOverlayPayload::Masks)
            .ok_or("mask volumes were requested twice")
    }
}

pub(super) fn load_marker_payloads(mut source: MarkerSet) -> Result<MarkerSet, String> {
    let intent = RenderIntent {
        marker_points: !source.points.is_empty(),
        marker_segments: !source.segments.is_empty(),
        mask_volumes: !source.masks.is_empty(),
        ..RenderIntent::default()
    };
    let mut context = MarkerPayloadContext {
        points: Some(std::mem::take(&mut source.points)),
        segments: Some(std::mem::take(&mut source.segments)),
        masks: Some(std::mem::take(&mut source.masks)),
    };
    // This feature-store adapter owns only marker/table/mask payloads. Projected and world
    // annotations are session-owned and intentionally absent from this narrowed registry, so its
    // descriptors never advertise loader operations this context cannot perform.
    let installed = OverlayRegistry::builtin();
    let marker_registry = OverlayRegistry::new(
        installed
            .descriptors()
            .iter()
            .copied()
            .filter(|descriptor| {
                matches!(
                    descriptor.semantic,
                    CompositionSemantic::MarkerPoints
                        | CompositionSemantic::MarkerSegments
                        | CompositionSemantic::MaskVolumes
                )
            }),
    )
    .map_err(|error| error.to_string())?;
    let payloads = marker_registry
        .load_requested(intent, &mut context)
        .map_err(|error| match error {
            OverlayLoadFailure::Unavailable(semantics) => {
                format!("scientific overlay capability is unavailable: {semantics:?}")
            }
            OverlayLoadFailure::Loader { plugin, error } => {
                format!(
                    "scientific overlay loader {} failed: {error}",
                    plugin.as_str()
                )
            }
        })?;
    for (_, payload) in payloads {
        match payload {
            ScientificOverlayPayload::Points(mut points) => source.points.append(&mut points),
            ScientificOverlayPayload::Segments(mut segments) => {
                source.segments.append(&mut segments)
            }
            ScientificOverlayPayload::Masks(mut masks) => source.masks.append(&mut masks),
        }
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "overlay-scientific"))]
    #[test]
    fn registry_loader_preserves_each_heterogeneous_marker_payload() {
        let source = MarkerSet {
            points: vec![MarkerPoint {
                position_zyx: [1.0, 2.0, 3.0],
                radius_world: 0.0,
                radius_pixels: 2.0,
                rgba: [1, 2, 3, 4],
            }],
            segments: vec![MarkerSegment {
                from_zyx: [0.0; 3],
                to_zyx: [1.0; 3],
                width_pixels: 1.0,
                rgba: [5, 6, 7, 8],
            }],
            ..MarkerSet::default()
        };
        assert_eq!(load_marker_payloads(source.clone()).unwrap(), source);
    }
}
