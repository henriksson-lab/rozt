//! Label-selection operations shared by the viewer and analysis adapters.
//! Part of the segmentation feature boundary.

use super::Session;
use crate::app::services::feature_store::{LabelCommand, ProofreadCommand};

impl Session {
    pub(in crate::app) fn clear_label_selection(self) {
        for layer in self.resources.features().label_layers().get_untracked() {
            let id = layer.id().clone();
            self.dispatch_proofread(ProofreadCommand::ClearSelection { layer: id.clone() });
            self.dispatch_label(LabelCommand::SetIsolate {
                layer: id.clone(),
                value: false,
            });
            self.dispatch_proofread(ProofreadCommand::SetMergePick {
                layer: id,
                value: None,
            });
        }
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::SelectionCleared,
            ),
        );
    }
}
