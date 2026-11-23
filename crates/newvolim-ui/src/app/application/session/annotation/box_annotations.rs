//! Dataset-local box commands share the native annotation mutation and undo boundary.
use super::Session;
use leptos::prelude::*;
use newvolim_protocol::{AnnotationSemantic, Box3dData, OrthogonalPlane};
use newvolim_scene::authoring::{Annotation, Geometry};
impl Session {
    pub(in crate::app) fn create_box_annotation(self) {
        if !self.activate_annotation_editor(false) {
            return;
        }
        let Some(image) = self.annotation_image() else {
            return;
        };
        let Some(layer) = self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| {
                Some(l.id) == self.resources.annotations().layer.get_untracked()
                    && l.kind == newvolim_protocol::AnnotationLayerKind::Annotation
            })
        else {
            self.fail("Select or create an annotation layer first");
            return;
        };

        let shape = image
            .storage
            .as_ref()
            .map(|s| {
                [
                    s.level0_shape_zyx[2],
                    s.level0_shape_zyx[1],
                    s.level0_shape_zyx[0],
                ]
            })
            .unwrap_or([1; 3]);
        let reference = self
            .resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.layer_id == 0);
        let focus = self.render_lifecycle.effective_focus();
        let center = reference.map_or(focus, |reference| {
            image
                .transform
                .world_to_voxel(reference.transform.voxel_to_world(focus))
        });
        let half = shape.map(|n| (n as f64 * 0.08).max(0.5));
        let bounds = Box3dData {
            dataset_id: layer.dataset_id,
            source_revision: layer.source_revision,
            min: std::array::from_fn(|a| center[a] - half[a]),
            max: std::array::from_fn(|a| center[a] + half[a]),
        };
        let mut item = Annotation::default();
        item.name = Some("3D box".into());
        item.plane.t = self.resources.workspace().timepoint.get_untracked() as i32;
        set_bounds(&mut item, bounds);
        self.add_annotation(item);
    }
    pub(in crate::app) fn commit_box_annotation(
        self,
        id: u64,
        original: Box3dData,
        next: Box3dData,
    ) {
        if original == next || next.validate().is_err() {
            return;
        }
        let Some(image) = self.annotation_image() else {
            return;
        };
        if image.source_revision != next.source_revision {
            return;
        }
        if !self
            .resources
            .annotations()
            .layers
            .get_untracked()
            .iter()
            .any(|l| {
                Some(l.id) == self.resources.annotations().layer.get_untracked()
                    && l.dataset_id == next.dataset_id
                    && l.source_revision == next.source_revision
            })
        {
            return;
        }
        if self.resources.annotations().selected.get_untracked() != Some(id) {
            return;
        }
        if !self.annotations.active().iter().any(|a| {
            a.id == id
                && !a.locked
                && matches!(&a.semantic,Some(AnnotationSemantic::Box3d(b)) if b==&original)
        }) {
            return;
        }
        self.edit_selected_annotation(move |item| {
            if item.id == id
                && matches!(&item.semantic,Some(AnnotationSemantic::Box3d(b)) if b==&original)
            {
                set_bounds(item, next);
            }
        });
    }
    /// Captured by a gesture. A camera/source/layout change invalidates its screen inverse.
    pub(in crate::app) fn box_edit_context(self) -> Vec<u8> {
        let camera = self.resources.presentation().camera().get_untracked();
        let sources = self
            .resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .map(|l| (l.instance_id, l.transform, l.source_revision))
            .collect::<Vec<_>>();
        serde_json::to_vec(&(
            self.identity.dataset().get_untracked(),
            self.identity.origin().get_untracked(),
            self.resources.annotations().instance.get_untracked(),
            self.resources.annotations().layer.get_untracked(),
            sources,
            camera.orientation,
            camera.zoom,
            self.render_lifecycle.effective_focus(),
            self.resources.workspace().focus.get_untracked(),
            self.resources.workspace().zoom_2d.get_untracked(),
            self.resources.workspace().crosshair.get_untracked(),
            self.resources.workspace().timepoint.get_untracked(),
            self.shell.layout_revision().get_untracked(),
        ))
        .unwrap_or_default()
    }
    pub(in crate::app) fn box_reference_corners(self, bounds: &Box3dData) -> Option<[[f64; 3]; 8]> {
        self.box_reference_corners_for(bounds, &self.annotation_image()?)
    }
    pub(in crate::app) fn box_reference_corners_for(
        self,
        bounds: &Box3dData,
        image: &newvolim_protocol::LayerChannelSummary,
    ) -> Option<[[f64; 3]; 8]> {
        if bounds.source_revision != image.source_revision || !image.visible {
            return None;
        }
        let reference = self
            .resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.layer_id == 0)?;
        Some(bounds.corners().map(|p| {
            reference
                .transform
                .world_to_voxel(image.transform.voxel_to_world(p))
        }))
    }
    pub(in crate::app) fn box_slice_geometry_for(
        self,
        bounds: &Box3dData,
        image: &newvolim_protocol::LayerChannelSummary,
        plane: OrthogonalPlane,
        cut: f64,
    ) -> Option<Geometry> {
        let mut geometry = newvolim_scene::authoring::box3d::slice_geometry(
            self.box_reference_corners_for(bounds, image)?,
            plane,
            cut,
        )?;
        geometry.translate(0.5, 0.5);
        Some(geometry)
    }
    pub(in crate::app) fn box_slice_geometry(
        self,
        bounds: &Box3dData,
        plane: OrthogonalPlane,
        cut: f64,
    ) -> Option<Geometry> {
        self.box_slice_geometry_for(bounds, &self.annotation_image()?, plane, cut)
    }
}
fn set_bounds(item: &mut Annotation, bounds: Box3dData) {
    // Compatibility XY contour supports generic object tables and hierarchy. Box3d remains the
    // authoritative geometry; fractional bounds are never rounded into a slice extrusion.
    item.geometry = Geometry::rect(bounds.min[0], bounds.min[1], bounds.max[0], bounds.max[1]);
    item.orthogonal_plane = OrthogonalPlane::Xy;
    item.plane.z = bounds.min[2].floor() as i32;
    item.semantic = Some(AnnotationSemantic::Box3d(bounds));
}
