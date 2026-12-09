//! Reactive service owner for the active dataset tab.

use newvolim_protocol::OrthogonalPlane;
use crate::dataset_workspace::{
    DatasetCommand, DatasetCommandBus, DatasetWorkspaceIdentity, WorkspaceCommand,
};
use leptos::prelude::*;
use newvolim_protocol::LayerChannelSummary;
use newvolim_protocol::PerPlane;
use newvolim_protocol::{CanonicalDatasetId, PinnedDatasetVersion};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum VolumeChannelMode {
    Volume,
    Isosurface,
    Hidden,
}

impl TryFrom<&str> for VolumeChannelMode {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "volume" => Ok(Self::Volume),
            "isosurface" => Ok(Self::Isosurface),
            "hidden" => Ok(Self::Hidden),
            other => Err(format!("unknown volume channel mode {other:?}")),
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct DatasetWorkspace {
    pub identity: ReadSignal<Option<DatasetWorkspaceIdentity>>,
    write_identity: WriteSignal<Option<DatasetWorkspaceIdentity>>,
    command_bus: StoredValue<DatasetCommandBus>,
    pub layers: ReadSignal<Vec<LayerChannelSummary>>,
    write_layers: WriteSignal<Vec<LayerChannelSummary>>,
    pub source_revision: ReadSignal<String>,
    write_source_revision: WriteSignal<String>,
    pub voxel_shape: ReadSignal<Option<[u32; 3]>>,
    write_voxel_shape: WriteSignal<Option<[u32; 3]>>,
    pub voxel_spacing: ReadSignal<[f64; 3]>,
    write_voxel_spacing: WriteSignal<[f64; 3]>,
    pub spatial_units: ReadSignal<[Option<String>; 3]>,
    write_spatial_units: WriteSignal<[Option<String>; 3]>,
    pub timepoint: ReadSignal<u32>,
    write_timepoint: WriteSignal<u32>,
    pub timepoint_count: ReadSignal<u32>,
    write_timepoint_count: WriteSignal<u32>,
    pub crosshair: ReadSignal<[u32; 3]>,
    write_crosshair: WriteSignal<[u32; 3]>,
    pub focus: ReadSignal<[f64; 3]>,
    write_focus: WriteSignal<[f64; 3]>,
    pub zoom_2d: ReadSignal<PerPlane<f64>>,
    write_zoom_2d: WriteSignal<PerPlane<f64>>,
    /// 2D camera offset from the focus (see `DatasetCommand::CameraOffsetChanged`).
    pub pan_2d: ReadSignal<[f64; 3]>,
    write_pan_2d: WriteSignal<[f64; 3]>,
    pub plane_interaction_active: ReadSignal<bool>,
    write_plane_interaction_active: WriteSignal<bool>,
    pub pyramid_shapes_xyz: ReadSignal<Vec<[u32; 3]>>,
    write_pyramid_shapes_xyz: WriteSignal<Vec<[u32; 3]>>,
    pub slice_windows: ReadSignal<HashMap<(u64, u32), [f64; 2]>>,
    write_slice_windows: WriteSignal<HashMap<(u64, u32), [f64; 2]>>,
    pub volume_channel_exclusions: ReadSignal<HashSet<(u64, u32)>>,
    write_volume_channel_exclusions: WriteSignal<HashSet<(u64, u32)>>,
    pub volume_channel_isosurfaces: ReadSignal<HashMap<(u64, u32), f32>>,
    write_volume_channel_isosurfaces: WriteSignal<HashMap<(u64, u32), f32>>,
}

/// Authority-bound command capability. Async work must capture this value before it starts;
/// completion can then only target the workspace generation that issued the request.
#[derive(Clone)]
pub(in crate::app) struct DatasetCommandScope {
    workspace: DatasetWorkspace,
    identity: Option<DatasetWorkspaceIdentity>,
}

impl DatasetCommandScope {
    pub fn dispatch(self, command: DatasetCommand) -> bool {
        let Some(identity) = self.identity else {
            return false;
        };
        self.workspace.apply(WorkspaceCommand {
            workspace: identity,
            command,
        })
    }
}

impl DatasetWorkspace {
    pub fn new() -> Self {
        let (identity, write_identity) = signal(None);
        let (layers, write_layers) = signal(Vec::new());
        let (source_revision, write_source_revision) = signal(String::new());
        let (voxel_shape, write_voxel_shape) = signal(None);
        let (voxel_spacing, write_voxel_spacing) = signal([1.0; 3]);
        let (spatial_units, write_spatial_units) = signal([None, None, None]);
        let (timepoint, write_timepoint) = signal(0);
        let (timepoint_count, write_timepoint_count) = signal(1);
        let (crosshair, write_crosshair) = signal([0; 3]);
        let (focus, write_focus) = signal([0.0; 3]);
        let (zoom_2d, write_zoom_2d) = signal(PerPlane::from_fn(|_| 1.0));
        let (pan_2d, write_pan_2d) = signal([0.0; 3]);
        let (plane_interaction_active, write_plane_interaction_active) = signal(false);
        let (pyramid_shapes_xyz, write_pyramid_shapes_xyz) = signal(Vec::new());
        let (slice_windows, write_slice_windows) = signal(HashMap::new());
        let (volume_channel_exclusions, write_volume_channel_exclusions) = signal(HashSet::new());
        let (volume_channel_isosurfaces, write_volume_channel_isosurfaces) = signal(HashMap::new());
        Self {
            identity,
            write_identity,
            command_bus: StoredValue::new(DatasetCommandBus::default()),
            layers,
            write_layers,
            source_revision,
            write_source_revision,
            voxel_shape,
            write_voxel_shape,
            voxel_spacing,
            write_voxel_spacing,
            spatial_units,
            write_spatial_units,
            timepoint,
            write_timepoint,
            timepoint_count,
            write_timepoint_count,
            crosshair,
            write_crosshair,
            focus,
            write_focus,
            zoom_2d,
            write_zoom_2d,
            pan_2d,
            write_pan_2d,
            plane_interaction_active,
            write_plane_interaction_active,
            pyramid_shapes_xyz,
            write_pyramid_shapes_xyz,
            slice_windows,
            write_slice_windows,
            volume_channel_exclusions,
            write_volume_channel_exclusions,
            volume_channel_isosurfaces,
            write_volume_channel_isosurfaces,
        }
    }

    pub fn activate(
        self,
        origin: String,
        source_id: String,
        dataset_id: CanonicalDatasetId,
        publication: PinnedDatasetVersion,
        source_revision: String,
    ) -> DatasetWorkspaceIdentity {
        let identity = self
            .command_bus
            .try_update_value(|bus| {
                bus.activate(origin, source_id, dataset_id, publication, source_revision)
            })
            .expect("dataset command bus is live");
        self.write_source_revision
            .set(identity.source_revision.clone());
        self.write_identity.set(Some(identity.clone()));
        identity
    }

    pub fn deactivate(self) {
        self.command_bus.update_value(DatasetCommandBus::deactivate);
        self.write_identity.set(None);
    }

    pub fn commands(self) -> DatasetCommandScope {
        DatasetCommandScope {
            workspace: self,
            identity: self.identity.get_untracked(),
        }
    }

    /// The sole mutation boundary. Callers cannot manufacture a fresh authority at completion:
    /// the envelope came from a scope captured when the operation was issued.
    fn apply(self, envelope: WorkspaceCommand) -> bool {
        if !self.command_bus.with_value(|bus| bus.accepts(&envelope)) {
            return false;
        }
        match envelope.command {
            DatasetCommand::ImageLayersLoaded(value) => self.write_layers.set(value),
            DatasetCommand::GeometryLoaded {
                voxel_shape,
                voxel_spacing,
                spatial_units,
                pyramid_shapes_xyz,
            } => {
                self.write_voxel_shape.set(voxel_shape);
                self.write_voxel_spacing.set(voxel_spacing);
                self.write_spatial_units.set(spatial_units);
                self.write_pyramid_shapes_xyz.set(pyramid_shapes_xyz);
            }
            DatasetCommand::TimeAxisLoaded(value) => self.write_timepoint_count.set(value.max(1)),
            DatasetCommand::NavigationMoved { focus, crosshair } => {
                // Focus and its containing voxel are one navigation fact. Keeping them in one
                // command prevents concurrent startup/view restoration from interleaving two
                // half-updates and presenting a slice that disagrees with the retained camera.
                // Along an axis the focus moved on, the 2D cameras recentre on it (as when panes
                // were always centred on the focus); a pan, or a cut change along another axis,
                // leaves the offset alone.
                let previous = self.focus.get_untracked();
                if (0..3).any(|axis| previous[axis] != focus[axis]) {
                    self.write_pan_2d.update(|offset| {
                        for axis in 0..3 {
                            if previous[axis] != focus[axis] {
                                offset[axis] = 0.0;
                            }
                        }
                    });
                }
                self.write_focus.set(focus);
                self.write_crosshair.set(crosshair);
            }
            DatasetCommand::CameraOffsetChanged(offset) => {
                if offset.iter().all(|value| value.is_finite()) {
                    self.write_pan_2d.set(offset);
                }
            }
            DatasetCommand::TimepointSelected(value) => self.write_timepoint.set(value),
            DatasetCommand::PlaneInteractionChanged(active) => {
                self.write_plane_interaction_active.set(active);
            }
            DatasetCommand::PlaneZoomChanged { plane, zoom } => self
                .write_zoom_2d
                .update(|values| *values.get_mut(plane) = zoom),
            DatasetCommand::SliceWindowsRestored(value) => self.write_slice_windows.set(value),
            DatasetCommand::VolumeRenderingChanged {
                exclusions,
                isosurfaces,
            } => {
                self.write_volume_channel_exclusions.set(exclusions);
                self.write_volume_channel_isosurfaces.set(isosurfaces);
            }
        }
        true
    }

    pub fn image_layers_loaded(self, layers: Vec<LayerChannelSummary>) {
        self.commands()
            .dispatch(DatasetCommand::ImageLayersLoaded(layers));
    }

    pub fn channel_changed(
        self,
        layer_id: u64,
        channel: u32,
        state: newvolim_protocol::ChannelStateInput,
    ) -> bool {
        let mut layers = self.layers.get_untracked();
        let Some(slot) = layers
            .iter_mut()
            .find(|layer| layer.layer_id == layer_id)
            .and_then(|layer| {
                layer
                    .channels
                    .iter_mut()
                    .find(|candidate| candidate.source_index == channel)
            })
        else {
            return false;
        };
        let visual_changed = slot.enabled != state.enabled
            || slot.color_srgb != state.color_srgb
            || slot.opacity != state.opacity
            || slot.inverted != state.inverted;
        slot.enabled = state.enabled;
        slot.color_srgb = state.color_srgb;
        slot.window_start = state.window_start;
        slot.window_end = state.window_end;
        slot.opacity = state.opacity;
        slot.inverted = state.inverted;
        self.commands()
            .dispatch(DatasetCommand::ImageLayersLoaded(layers));
        visual_changed
    }

    pub fn layer_visibility_changed(self, layer_id: u64, visible: bool) {
        let mut layers = self.layers.get_untracked();
        if let Some(layer) = layers.iter_mut().find(|layer| layer.layer_id == layer_id) {
            layer.visible = visible;
            self.commands()
                .dispatch(DatasetCommand::ImageLayersLoaded(layers));
        }
    }

    pub fn geometry_loaded(
        self,
        voxel_shape: Option<[u32; 3]>,
        voxel_spacing: [f64; 3],
        spatial_units: [Option<String>; 3],
        pyramid_shapes_xyz: Vec<[u32; 3]>,
    ) {
        self.commands().dispatch(DatasetCommand::GeometryLoaded {
            voxel_shape,
            voxel_spacing,
            spatial_units,
            pyramid_shapes_xyz,
        });
    }

    pub fn time_axis_loaded(self, count: u32) {
        self.commands()
            .dispatch(DatasetCommand::TimeAxisLoaded(count));
    }

    /// The centre of a 2D pane's camera: the focus plus the camera offset on the plane's axes
    /// (untracked).
    pub fn pane_camera_untracked(self, plane: OrthogonalPlane) -> [f64; 3] {
        pane_camera(self.focus.get_untracked(), self.pan_2d.get_untracked(), plane)
    }

    /// Tracked variant of [`Self::pane_camera_untracked`].
    pub fn pane_camera(self, plane: OrthogonalPlane) -> [f64; 3] {
        pane_camera(self.focus.get(), self.pan_2d.get(), plane)
    }

    /// Point this plane's camera at `camera` (its two visible axes) without moving the crosshair.
    pub fn pan_pane_to(self, plane: OrthogonalPlane, camera: [f64; 3]) {
        let focus = self.focus.get_untracked();
        let (h, v, _) = plane.axes();
        let mut offset = self.pan_2d.get_untracked();
        offset[h] = camera[h] - focus[h];
        offset[v] = camera[v] - focus[v];
        self.commands()
            .dispatch(DatasetCommand::CameraOffsetChanged(offset));
    }

    pub fn zoom_restored(self, zoom: PerPlane<f64>) {
        for (plane, value) in zoom.iter() {
            self.commands().dispatch(DatasetCommand::PlaneZoomChanged {
                plane,
                zoom: *value,
            });
        }
    }

    pub fn slice_windows_restored(self, windows: HashMap<(u64, u32), [f64; 2]>) {
        self.commands()
            .dispatch(DatasetCommand::SliceWindowsRestored(windows));
    }

    pub fn slice_window_changed(self, key: (u64, u32), window: [f64; 2]) {
        let mut value = self.slice_windows.get_untracked();
        value.insert(key, window);
        self.commands()
            .dispatch(DatasetCommand::SliceWindowsRestored(value));
    }

    pub fn slice_windows_extended(self, values: impl IntoIterator<Item = ((u64, u32), [f64; 2])>) {
        let mut windows = self.slice_windows.get_untracked();
        windows.extend(values);
        self.commands()
            .dispatch(DatasetCommand::SliceWindowsRestored(windows));
    }

    pub fn slice_windows_retained(self, held: &HashSet<(u64, u32)>) {
        let mut windows = self.slice_windows.get_untracked();
        windows.retain(|key, _| held.contains(key));
        self.commands()
            .dispatch(DatasetCommand::SliceWindowsRestored(windows));
    }

    pub fn volume_rendering_restored(
        self,
        exclusions: HashSet<(u64, u32)>,
        isosurfaces: HashMap<(u64, u32), f32>,
    ) {
        self.commands()
            .dispatch(DatasetCommand::VolumeRenderingChanged {
                exclusions,
                isosurfaces,
            });
    }

    pub fn volume_channel_mode_changed(
        self,
        key: (u64, u32),
        mode: VolumeChannelMode,
        default_isovalue: f32,
    ) {
        let mut exclusions = self.volume_channel_exclusions.get_untracked();
        let mut isosurfaces = self.volume_channel_isosurfaces.get_untracked();
        if mode == VolumeChannelMode::Hidden {
            exclusions.insert(key);
        } else {
            exclusions.remove(&key);
        }
        if mode == VolumeChannelMode::Isosurface {
            isosurfaces.entry(key).or_insert(default_isovalue);
        } else {
            isosurfaces.remove(&key);
        }
        self.commands()
            .dispatch(DatasetCommand::VolumeRenderingChanged {
                exclusions,
                isosurfaces,
            });
    }

    pub fn volume_isosurface_changed(self, key: (u64, u32), value: f32) {
        let mut isosurfaces = self.volume_channel_isosurfaces.get_untracked();
        isosurfaces.insert(key, value);
        self.commands()
            .dispatch(DatasetCommand::VolumeRenderingChanged {
                exclusions: self.volume_channel_exclusions.get_untracked(),
                isosurfaces,
            });
    }
}

/// `focus` moved by the camera offset along the plane's two visible axes.
pub(in crate::app) fn pane_camera(focus: [f64; 3], offset: [f64; 3], plane: OrthogonalPlane) -> [f64; 3] {
    let (h, v, _) = plane.axes();
    let mut camera = focus;
    camera[h] += offset[h];
    camera[v] += offset[v];
    camera
}
