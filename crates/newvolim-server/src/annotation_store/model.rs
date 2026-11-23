use std::path::{Path, PathBuf};

use newvolim_protocol::{AnnotationLayerKind, LandmarkCoordinateSystem};
use newvolim_scene::authoring::Annotation;
use serde::{Deserialize, Serialize};

use crate::session_store::SessionStore;

pub(crate) const MAX_ANNOTATION_BYTES: usize = 128 * 1024 * 1024;

pub(super) const fn annotation_layer_schema_version() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AnnotationLayerDescriptor {
    pub(super) kind: AnnotationLayerKind,
    pub(super) schema_version: u32,
    pub(super) dataset_id: String,
    pub(super) source_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) coordinate_system: Option<LandmarkCoordinateSystem>,
}

pub(super) fn is_descendant(items: &[Annotation], child: u64, ancestor: u64) -> bool {
    let mut current = Some(child);
    for _ in 0..items.len() {
        current = current
            .and_then(|id| items.iter().find(|item| item.id == id))
            .and_then(|item| item.parent);
        if current == Some(ancestor) {
            return true;
        }
        if current.is_none() {
            break;
        }
    }
    false
}

pub(super) fn validate_annotation(item: &Annotation) -> Result<(), String> {
    if let Some(newvolim_protocol::AnnotationSemantic::Graph(graph)) = &item.semantic {
        graph.validate()?;
        if item.dense_region || item.stroke_width.is_some() {
            return Err(
                "trace graphs are network geometry, not dense regions or pixel-supervision strokes"
                    .into(),
            );
        }
    }
    if let Some(newvolim_protocol::AnnotationSemantic::Box3d(bounds)) = &item.semantic {
        bounds.validate()?;
        if item.dense_region || item.stroke_width.is_some() { return Err("boxes are spatial regions, not pixel-supervision strokes".into()); }
    }
    let mut count = 0;
    let mut valid = true;
    item.geometry.for_each_point(&mut |point| {
        count += 1;
        valid &= point.iter().all(|coordinate| coordinate.is_finite());
    });
    let limit = if matches!(
        item.semantic,
        Some(newvolim_protocol::AnnotationSemantic::Graph(_))
    ) {
        2_000_000
    } else {
        65_536
    };
    if !valid || count == 0 || count > limit {
        return Err(
            "annotation coordinates must be finite and within the annotation point budget".into(),
        );
    }
    if item
        .stroke_width
        .is_some_and(|width| !width.is_finite() || width <= 0.0)
    {
        return Err("stroke width must be positive and finite".into());
    }
    if item.measurements.values().any(|value| !value.is_finite()) {
        return Err("measurements must be finite".into());
    }
    item.properties.validate().map_err(str::to_owned)?;
    Ok(())
}

pub(super) fn validate_landmark(
    landmark: &newvolim_protocol::LandmarkData,
    layer_coordinate_system: Option<&LandmarkCoordinateSystem>,
) -> Result<(), String> {
    let coordinates: &[f64] = match &landmark.position {
        newvolim_protocol::LandmarkPosition::D2 { coordinates } => coordinates,
        newvolim_protocol::LandmarkPosition::D3 { coordinates } => coordinates,
    };
    if coordinates.iter().any(|value| !value.is_finite()) {
        return Err("landmark coordinates must be finite".into());
    }
    validate_landmark_coordinate_system(&landmark.coordinate_system)?;
    if landmark.coordinate_system.axes.len() != coordinates.len() {
        return Err("landmark coordinate axes and units must match its dimensionality".into());
    }
    if let Some(expected) = layer_coordinate_system {
        if expected != &landmark.coordinate_system {
            return Err("landmark coordinate system differs from its layer".into());
        }
    }
    if landmark.confidence.is_some_and(|value| !value.is_finite()) {
        return Err("landmark confidence must be finite".into());
    }
    Ok(())
}

pub(super) fn validate_landmark_coordinate_system(
    coordinate_system: &LandmarkCoordinateSystem,
) -> Result<(), String> {
    use newvolim_protocol::Axis3;

    if coordinate_system.id.trim().is_empty()
        || coordinate_system.dataset_id.trim().is_empty()
        || coordinate_system.source_revision.trim().is_empty()
    {
        return Err("landmark coordinate-system identity and source revision are required".into());
    }
    if coordinate_system.units.len() != coordinate_system.axes.len()
        || !matches!(
            coordinate_system.axes.as_slice(),
            [Axis3::X, Axis3::Y] | [Axis3::X, Axis3::Y, Axis3::Z]
        )
    {
        return Err("landmark coordinate systems must declare canonical XY or XYZ axes and one unit per axis".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct AnnotationDatasetKey {
    pub(super) dataset: newvolim_protocol::CanonicalDatasetId,
    pub(super) canonical_root: PathBuf,
    pub(super) publication: newvolim_protocol::PinnedDatasetVersion,
    pub(super) source_revision: String,
}

impl AnnotationDatasetKey {
    pub(super) fn new(
        authority: &SessionStore,
        _dataset: &str,
        root: &Path,
    ) -> Result<Self, String> {
        let canonical_root = root
            .canonicalize()
            .map_err(|error| format!("resolve annotation root {}: {error}", root.display()))?;
        let dataset = crate::dataset_identity::stable_dataset_id(&canonical_root)?;
        let (publication, source_revision) = authority.source_authority(dataset.as_str(), root)?;
        Ok(Self {
            dataset,
            canonical_root,
            publication,
            source_revision,
        })
    }
}
