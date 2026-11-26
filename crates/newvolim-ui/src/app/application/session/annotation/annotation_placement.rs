//! Annotation placement application operations.
// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::Session;
use crate::app::features::annotations::placement::effective_placement;
use crate::scene_requests::SceneMutation;
use leptos::prelude::*;
use newvolim_protocol::{ImageInstancePlacementEdit, RigidPlacement};

impl Session {
    pub(in crate::app) fn placement_key(self, instance: &str) -> String {
        format!(
            "{}:{instance}",
            self.identity.dataset().get_untracked().unwrap_or_default()
        )
    }

    pub(in crate::app) fn set_image_placement(
        self,
        layer_id: u64,
        pose: RigidPlacement,
        remember: bool,
    ) {
        if self.workspace_requests.identity().is_none() {
            return;
        }
        let Some(layer) = self
            .resources
            .workspace()
            .layers
            .get_untracked()
            .into_iter()
            .find(|l| l.layer_id == layer_id)
        else {
            return;
        };
        if layer_id == 0 {
            self.fail("The reference image is fixed");
            return;
        }
        let key = self.placement_key(&layer.instance_id);
        let previous = effective_placement(&layer);
        let edit = ImageInstancePlacementEdit {
            placement: pose,
            source_revision: layer.source_revision.clone(),
            physical_unit: self.resources.workspace().spatial_units.get_untracked()[0]
                .clone()
                .unwrap_or_default(),
        };
        self.queue_scene_mutation(SceneMutation::Placement {
            layer: layer_id,
            edit,
            remember_previous: (remember && previous != pose).then_some((key, previous)),
        });
    }
}
