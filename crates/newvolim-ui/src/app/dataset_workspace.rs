//! Reactive owner for the active dataset tab.

use super::{LayerChannelSummary, PerPlane};
use crate::dataset_workspace::{DatasetCommand, DatasetCommandBus, DatasetWorkspaceIdentity};
use leptos::prelude::*;
use newvolim_protocol::{DatasetId, PinnedDatasetVersion};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) struct DatasetWorkspace {
    pub identity: RwSignal<Option<DatasetWorkspaceIdentity>>,
    command_bus: StoredValue<DatasetCommandBus>,
    pub layers: RwSignal<Vec<LayerChannelSummary>>,
    pub source_revision: RwSignal<String>,
    pub voxel_shape: RwSignal<Option<[u32; 3]>>,
    pub voxel_spacing: RwSignal<[f64; 3]>,
    pub spatial_units: RwSignal<[Option<String>; 3]>,
    pub timepoint: RwSignal<u32>,
    pub timepoint_count: RwSignal<u32>,
    pub crosshair: RwSignal<[u32; 3]>,
    pub focus: RwSignal<[f64; 3]>,
    pub zoom_2d: RwSignal<PerPlane<f64>>,
    pub pyramid_shapes_xyz: RwSignal<Vec<[u32; 3]>>,
    pub slice_windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    pub volume_channel_exclusions: RwSignal<HashSet<(u64, usize)>>,
    pub volume_channel_isosurfaces: RwSignal<HashMap<(u64, usize), f32>>,
}

impl DatasetWorkspace {
    pub fn new() -> Self {
        Self {
            identity: RwSignal::new(None),
            command_bus: StoredValue::new(DatasetCommandBus::default()),
            layers: RwSignal::new(Vec::new()),
            source_revision: RwSignal::new(String::new()),
            voxel_shape: RwSignal::new(None),
            voxel_spacing: RwSignal::new([1.0; 3]),
            spatial_units: RwSignal::new([None, None, None]),
            timepoint: RwSignal::new(0),
            timepoint_count: RwSignal::new(1),
            crosshair: RwSignal::new([0; 3]),
            focus: RwSignal::new([0.0; 3]),
            zoom_2d: RwSignal::new(PerPlane::from_fn(|_| 1.0)),
            pyramid_shapes_xyz: RwSignal::new(Vec::new()),
            slice_windows: RwSignal::new(HashMap::new()),
            volume_channel_exclusions: RwSignal::new(HashSet::new()),
            volume_channel_isosurfaces: RwSignal::new(HashMap::new()),
        }
    }

    pub fn activate(
        self,
        dataset_id: DatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> DatasetWorkspaceIdentity {
        let identity = self
            .command_bus
            .try_update_value(|bus| bus.activate(dataset_id, publication, source_revision))
            .expect("dataset command bus is live");
        self.identity.set(Some(identity.clone()));
        identity
    }

    pub fn rebind_source_revision(
        self,
        dataset_id: &DatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> bool {
        let identity = self
            .command_bus
            .try_update_value(|bus| {
                bus.rebind_source_revision(dataset_id, publication, source_revision)
            })
            .flatten();
        if let Some(identity) = identity {
            self.identity.set(Some(identity));
            true
        } else {
            false
        }
    }

    pub fn deactivate(self) {
        self.command_bus.update_value(DatasetCommandBus::deactivate);
        self.identity.set(None);
    }

    /// The sole write boundary used by navigation components. The identity check makes a queued
    /// command from an inactive tab a no-op by construction.
    pub fn dispatch(self, command: DatasetCommand) -> bool {
        let Some(envelope) = self.command_bus.with_value(|bus| bus.command(command)) else {
            return false;
        };
        if !self.command_bus.with_value(|bus| bus.accepts(&envelope)) {
            return false;
        }
        match envelope.command {
            DatasetCommand::SetFocus(value) => self.focus.set(value),
            DatasetCommand::SetCrosshair(value) => self.crosshair.set(value),
            DatasetCommand::SetTimepoint(value) => self.timepoint.set(value),
            DatasetCommand::SetPlaneZoom { plane, zoom } => {
                self.zoom_2d.update(|values| *values.get_mut(plane) = zoom)
            }
            DatasetCommand::InvalidateTiles => {}
        }
        true
    }
}
