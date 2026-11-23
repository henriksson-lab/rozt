use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use newvolim_render::AnnotationPrimitiveBatch;
use newvolim_scene::{AnnotationId, Scene};

/// Canonical annotation records and every revision-derived renderer/index projection.
///
/// `Scene` currently stores both image layers and annotations, so it lives here to keep the
/// annotation record set authoritative. `LayerSceneState` receives narrow scene borrows for image
/// presentation changes; it never owns or duplicates annotation records.
#[derive(Clone, Debug, Default)]
pub(in crate::session) struct AnnotationSceneState {
    pub(in crate::session) scene: Scene,
    pub(in crate::session) next_id: u64,
    pub(in crate::session) landmark_ids: Arc<HashSet<AnnotationId>>,
    pub(in crate::session) graph_volume_modes: Arc<HashMap<AnnotationId, bool>>,
    pub(in crate::session) source_ids: Arc<HashMap<AnnotationId, u64>>,
    pub(in crate::session) instance_owners:
        Arc<HashMap<AnnotationId, newvolim_protocol::ImageAnnotationOwner>>,
    /// Source-semantic projections that intentionally bypass per-geometry `Scene` staging.
    /// They are immutable and merged with ordinary scene annotations only when a revision binds.
    pub(in crate::session) authored_overlays: Arc<AnnotationPrimitiveBatch>,
    pub(in crate::session) overlays: Arc<AnnotationPrimitiveBatch>,
    pub(in crate::session) native_world: Option<palace_frame::NativeWorldAnnotationPacket>,
    pub(in crate::session) portable_world:
        Option<palace_core::gpu::world_annotation::WorldAnnotationPacket>,
    pub(in crate::session) portable_mesh:
        Option<palace_core::gpu::world_mesh::IndexedWorldMeshPacket>,
    /// Geometry-only acceleration structure paired with `portable_mesh`. Display-only style
    /// edits replace the packet's tiny style table without rebuilding this immutable index.
    pub(in crate::session) mesh_pick: Option<Arc<super::mesh_assets::IndexedWorldMeshPickIndex>>,
    pub(in crate::session) defer_portable_fusion: bool,
    pub(in crate::session) prepared_overlay:
        Option<Arc<palace_core::gpu::scene_overlay::SceneOverlayPacket>>,
}

impl AnnotationSceneState {
    pub(in crate::session) fn reset_for_dataset(&mut self) {
        *self = Self::default();
    }
}
use std::{fs, path::Path};

use newvolim_scene::{Annotation, AnnotationGeometry};

use crate::session::annotations::document::{
    AnnotationDocument, ANNOTATION_DOCUMENT_VERSION, MAX_ANNOTATION_VERTICES,
};
use crate::session::model::{DatasetSourceState, SessionError};

impl AnnotationSceneState {
    /// Projects the visible perimeter of a persisted annotation to display-only level-zero voxel
    /// points. Rectangles and ellipses deliberately become their outlines here: physical scene
    /// geometry remains authoritative while the 2D canvas receives enough points to draw the
    /// same shape without inventing a voxel-aligned ROI.
    /// A caller must keep the physical geometry as the source of truth and avoid drawing a
    /// marker if any vertex cannot be inverted safely.
    pub(in crate::session) fn annotation_voxel_points(
        &self,
        dataset_source: &DatasetSourceState,
        annotation: &Annotation,
    ) -> Result<Vec<[u64; 3]>, SessionError> {
        let points: Vec<[f64; 3]> = match &annotation.geometry {
            AnnotationGeometry::Point(point) => vec![*point],
            AnnotationGeometry::Polyline(points) | AnnotationGeometry::Polygon(points) => {
                points.clone()
            }
            // A mesh has topology, not a single perimeter: avoid joining vertices into a false 2D polygon.
            AnnotationGeometry::TriangleMesh { .. } => return Ok(Vec::new()),
            AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_) => return Ok(Vec::new()),
            AnnotationGeometry::Rectangle { center, half_axes } => {
                let [first, second] = *half_axes;
                vec![
                    std::array::from_fn(|axis| center[axis] - first[axis] - second[axis]),
                    std::array::from_fn(|axis| center[axis] + first[axis] - second[axis]),
                    std::array::from_fn(|axis| center[axis] + first[axis] + second[axis]),
                    std::array::from_fn(|axis| center[axis] - first[axis] + second[axis]),
                ]
            }
            AnnotationGeometry::Ellipse { center, radii } => (0..32)
                .map(|index| {
                    let angle = std::f64::consts::TAU * index as f64 / 32.0;
                    std::array::from_fn(|axis| {
                        center[axis] + radii[0][axis] * angle.cos() + radii[1][axis] * angle.sin()
                    })
                })
                .collect(),
        };
        points
            .iter()
            .copied()
            .map(|physical| dataset_source.physical_point_voxel_xyz(physical))
            .collect()
    }

    /// Removes an annotation by its stable session-local identifier. Coordinates remain owned by
    /// the scene until this explicit operation; reopening a dataset is the other deliberate
    /// reset boundary.
    pub(in crate::session) fn remove_annotation(
        &mut self,
        id: AnnotationId,
    ) -> Result<Annotation, SessionError> {
        let removed = self.scene.remove_annotation(id).ok_or_else(|| {
            SessionError::Annotation(format!("annotation {} does not exist", id.0))
        })?;
        Ok(removed)
    }

    /// Export only stable physical annotation state. This is an explicit desktop action; the
    /// app never writes annotations merely by opening a dataset.
    pub(in crate::session) fn export_annotations(
        &self,
        dataset_source: &DatasetSourceState,
        path: impl AsRef<Path>,
    ) -> Result<(), SessionError> {
        let dataset_root = dataset_source.root().ok_or_else(|| {
            SessionError::AnnotationDocument(
                "open an OME-Zarr dataset before exporting annotations".into(),
            )
        })?;
        let document = AnnotationDocument {
            format_version: if self.scene.annotations().iter().any(|a| {
                matches!(
                    a.geometry,
                    AnnotationGeometry::TriangleMesh { .. } | AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_)
                )
            }) {
                ANNOTATION_DOCUMENT_VERSION
            } else {
                1
            },
            dataset_root: dataset_root.display().to_string(),
            coordinate_units: Self::annotation_coordinate_units(dataset_source),
            annotations: self.scene.annotations().to_vec(),
        };
        let encoded = serde_json::to_vec_pretty(&document)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        fs::write(path, encoded)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))
    }

    /// Validate the entire document before changing session state. Importing annotations for a
    /// different canonical root is rejected rather than relying on coincidental voxel geometry.
    pub(in crate::session) fn import_annotations(
        &mut self,
        dataset_source: &DatasetSourceState,
        path: impl AsRef<Path>,
    ) -> Result<(), SessionError> {
        self.import_annotation_document(dataset_source, path.as_ref(), false)
    }

    /// Merge a dataset-bound document atomically, assigning fresh IDs while retaining existing annotations.
    pub(in crate::session) fn merge_annotations(
        &mut self,
        dataset_source: &DatasetSourceState,
        path: impl AsRef<Path>,
    ) -> Result<(), SessionError> {
        self.import_annotation_document(dataset_source, path.as_ref(), true)
    }

    fn annotation_coordinate_units(dataset_source: &DatasetSourceState) -> Option<String> {
        let (_, units) = dataset_source.spatial_calibration().ok()?;
        let first = units[0].clone()?;
        units
            .iter()
            .all(|u| u.as_deref() == Some(first.as_str()))
            .then_some(first)
    }

    pub(in crate::session) fn import_annotation_document(
        &mut self,
        dataset_source: &DatasetSourceState,
        path: &Path,
        merge: bool,
    ) -> Result<(), SessionError> {
        let bytes =
            fs::read(path).map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        let document: AnnotationDocument = serde_json::from_slice(&bytes)
            .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        if !(1..=ANNOTATION_DOCUMENT_VERSION).contains(&document.format_version) {
            return Err(SessionError::AnnotationDocument(format!(
                "unsupported annotation document version {}",
                document.format_version
            )));
        }
        let dataset_root = dataset_source.root().ok_or_else(|| {
            SessionError::AnnotationDocument(
                "open an OME-Zarr dataset before importing annotations".into(),
            )
        })?;
        if document.dataset_root != dataset_root.display().to_string() {
            return Err(SessionError::AnnotationDocument(
                "annotation document belongs to a different dataset root".into(),
            ));
        }
        let has_mesh = document.annotations.iter().any(|a| {
            matches!(
                a.geometry,
                AnnotationGeometry::TriangleMesh { .. } | AnnotationGeometry::MeshAsset(_) | AnnotationGeometry::MeshAssets(_)
            )
        });
        if has_mesh
            && (document.format_version < 2
                || document.coordinate_units.is_none()
                || document.coordinate_units != Self::annotation_coordinate_units(dataset_source))
        {
            return Err(SessionError::AnnotationDocument(
                "mesh document requires version 2 and matching explicit physical coordinate units"
                    .into(),
            ));
        }
        let mut scene = if merge {
            self.scene.clone()
        } else {
            Scene::default()
        };
        let mut next_annotation_id = if merge { self.next_id } else { 0_u64 };
        for mut annotation in document.annotations {
            if merge {
                annotation.id = AnnotationId(next_annotation_id);
            }
            annotation
                .geometry
                .validate()
                .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
            next_annotation_id =
                next_annotation_id.max(annotation.id.0.checked_add(1).ok_or_else(|| {
                    SessionError::AnnotationDocument(
                        "annotation identifier space is exhausted".into(),
                    )
                })?);
            scene
                .insert_annotation(annotation)
                .map_err(|error| SessionError::AnnotationDocument(error.to_string()))?;
        }
        self.scene = scene;
        self.next_id = next_annotation_id;
        Ok(())
    }

    /// Test-only: a point at an exact physical position, bypassing voxel rounding. Pick tests
    /// place annotations on a pixel's own ray at a chosen distance from the first-opacity
    /// surface, which only means something if the point is *exactly* there.
    #[cfg(test)]
    pub(in crate::session) fn add_point_annotation_physical(
        &mut self,
        label: impl Into<String>,
        physical: [f64; 3],
    ) -> Result<Annotation, SessionError> {
        let geometry = AnnotationGeometry::Point(physical);
        geometry
            .validate()
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.insert_annotation(label, geometry)
    }

    /// Add a point from the linked slice crosshair. `voxel_xyz` is converted through the first
    /// displayed NGFF level before being retained, so annotations never encode an accidental
    /// cubic-voxel assumption.
    pub(in crate::session) fn add_point_annotation(
        &mut self,
        dataset_source: &DatasetSourceState,
        label: impl Into<String>,
        voxel_xyz: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        dataset_source.validate_voxel_point(voxel_xyz)?;
        let physical = dataset_source.physical_point(voxel_xyz)?;
        self.insert_annotation(label, AnnotationGeometry::Point(physical))
    }

    /// Add a polygon from level-zero voxel vertices. The persisted geometry is converted through
    /// the declared NGFF transform point-by-point, so a planar 2D ROI remains physically correct
    /// on anisotropic data rather than storing display-pixel or cubic-voxel coordinates.
    pub(in crate::session) fn add_polygon_annotation(
        &mut self,
        dataset_source: &DatasetSourceState,
        label: impl Into<String>,
        voxel_points: impl IntoIterator<Item = [u64; 3]>,
    ) -> Result<Annotation, SessionError> {
        // Stop consuming as soon as the bounded document format is exceeded.  This method is
        // also used below the Tauri command boundary, so callers passing a streaming iterator
        // cannot force an unbounded intermediate allocation before validation.
        let voxel_points = voxel_points
            .into_iter()
            .take(MAX_ANNOTATION_VERTICES + 1)
            .collect::<Vec<_>>();
        if voxel_points.len() > MAX_ANNOTATION_VERTICES {
            return Err(SessionError::Annotation(format!(
                "annotation has more than {MAX_ANNOTATION_VERTICES} vertices"
            )));
        }
        let physical = voxel_points
            .into_iter()
            .map(|point| {
                dataset_source.validate_voxel_point(point)?;
                dataset_source.physical_point(point)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.insert_annotation(label, AnnotationGeometry::Polygon(physical))
    }

    /// Add an axis-aligned-on-the-selected-slice rectangle from opposite level-zero voxel
    /// corners. The resulting centre and half axes remain fully physical, so anisotropic and
    /// affine NGFF datasets do not acquire display-pixel geometry.
    pub(in crate::session) fn add_rectangle_annotation(
        &mut self,
        dataset_source: &DatasetSourceState,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let (center, half_axes) = Self::planar_roi_basis(dataset_source, first, opposite)?;
        self.insert_annotation(label, AnnotationGeometry::Rectangle { center, half_axes })
    }

    /// Add an ellipse inscribed in the rectangle defined by two opposite voxel corners.
    pub(in crate::session) fn add_ellipse_annotation(
        &mut self,
        dataset_source: &DatasetSourceState,
        label: impl Into<String>,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<Annotation, SessionError> {
        let (center, radii) = Self::planar_roi_basis(dataset_source, first, opposite)?;
        self.insert_annotation(label, AnnotationGeometry::Ellipse { center, radii })
    }

    fn planar_roi_basis(
        dataset_source: &DatasetSourceState,
        first: [u64; 3],
        opposite: [u64; 3],
    ) -> Result<([f64; 3], [[f64; 3]; 2]), SessionError> {
        dataset_source.validate_voxel_point(first)?;
        dataset_source.validate_voxel_point(opposite)?;
        let fixed_axes = (0..3).filter(|&axis| first[axis] == opposite[axis]).count();
        if fixed_axes != 1 {
            return Err(SessionError::Annotation(
                "rectangle and ellipse corners must share exactly one slice axis".into(),
            ));
        }
        let varying = (0..3)
            .filter(|&axis| first[axis] != opposite[axis])
            .collect::<Vec<_>>();
        let mut first_axis = first;
        first_axis[varying[0]] = opposite[varying[0]];
        let mut second_axis = first;
        second_axis[varying[1]] = opposite[varying[1]];
        let first_physical = dataset_source.physical_point(first)?;
        let opposite_physical = dataset_source.physical_point(opposite)?;
        let first_axis_physical = dataset_source.physical_point(first_axis)?;
        let second_axis_physical = dataset_source.physical_point(second_axis)?;
        Ok((
            std::array::from_fn(|axis| (first_physical[axis] + opposite_physical[axis]) * 0.5),
            [
                std::array::from_fn(|axis| {
                    (first_axis_physical[axis] - first_physical[axis]) * 0.5
                }),
                std::array::from_fn(|axis| {
                    (second_axis_physical[axis] - first_physical[axis]) * 0.5
                }),
            ],
        ))
    }

    pub(in crate::session) fn insert_annotation(
        &mut self,
        label: impl Into<String>,
        geometry: AnnotationGeometry,
    ) -> Result<Annotation, SessionError> {
        let id = AnnotationId(self.next_id);
        let next_annotation_id = self.next_id.checked_add(1).ok_or_else(|| {
            SessionError::Annotation("annotation identifier space is exhausted".into())
        })?;
        let annotation = Annotation::new(id, label, geometry, [255, 216, 72])
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.scene
            .insert_annotation(annotation.clone())
            .map_err(|error| SessionError::Annotation(error.to_string()))?;
        self.next_id = next_annotation_id;
        Ok(annotation)
    }
}
