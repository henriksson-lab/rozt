//! Analysis workspace view models and embedding projection math.

use crate::workspace_presentation::PaneId;
use leptos::prelude::*;
use newvolim_protocol::{
    DatasetImageDescriptor, LabelSummary, LayerChannelSummary, OrthogonalPlane,
};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::app) enum AnalysisHistogramMode {
    #[default]
    Single,
    SplitSeparate,
    SplitOverlap,
}

impl AnalysisHistogramMode {
    pub(in crate::app) fn from_id(id: &str) -> Self {
        match id {
            "split-separate" => Self::SplitSeparate,
            "split-overlap" => Self::SplitOverlap,
            _ => Self::Single,
        }
    }

    pub(in crate::app) const fn is_split(self) -> bool {
        !matches!(self, Self::Single)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct AnalysisLabelPreference {
    pub(in crate::app) visible: bool,
    pub(in crate::app) opacity: f64,
    pub(in crate::app) outline: bool,
}

impl Default for AnalysisLabelPreference {
    fn default() -> Self {
        Self {
            visible: false,
            opacity: 0.65,
            outline: false,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct EmbeddingCanvasTransform {
    pub(in crate::app) min: [f32; 2],
    pub(in crate::app) scale: [f32; 2],
    pub(in crate::app) size: [f64; 2],
}

impl EmbeddingCanvasTransform {
    pub(in crate::app) fn point(self, coordinates: &[f32]) -> Option<[f64; 2]> {
        let [x, y] = *coordinates.first_chunk::<2>()?;
        Some([
            10.0 + f64::from((x - self.min[0]) * self.scale[0]) * (self.size[0] - 20.0),
            self.size[1]
                - 10.0
                - f64::from((y - self.min[1]) * self.scale[1]) * (self.size[1] - 20.0),
        ])
    }

    pub(in crate::app) fn coordinate(self, point: [f64; 2]) -> [f64; 2] {
        let x_fraction = ((point[0] - 10.0) / (self.size[0] - 20.0).max(1.0)).clamp(0.0, 1.0);
        let y_fraction =
            ((self.size[1] - 10.0 - point[1]) / (self.size[1] - 20.0).max(1.0)).clamp(0.0, 1.0);
        [
            f64::from(self.min[0]) + x_fraction / f64::from(self.scale[0]),
            f64::from(self.min[1]) + y_fraction / f64::from(self.scale[1]),
        ]
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct Embedding3dTransform {
    pub(in crate::app) center: [f32; 3],
    pub(in crate::app) scale: f64,
    pub(in crate::app) size: [f64; 2],
    pub(in crate::app) camera: [f64; 3],
}

impl Embedding3dTransform {
    pub(in crate::app) fn point(self, coordinates: &[f32]) -> Option<[f64; 2]> {
        let [x, y, z] = *coordinates.first_chunk::<3>()?;
        let [yaw, pitch, zoom] = self.camera;
        let x = f64::from(x - self.center[0]);
        let y = f64::from(y - self.center[1]);
        let z = f64::from(z - self.center[2]);
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let rotated_x = cy * x + sy * z;
        let yaw_z = -sy * x + cy * z;
        let rotated_y = cp * y - sp * yaw_z;
        let depth = sp * y + cp * yaw_z;
        let perspective = (1.0 + depth * self.scale * 0.0008).clamp(0.55, 1.8);
        let scale = self.scale * zoom / perspective;
        Some([
            self.size[0] * 0.5 + rotated_x * scale,
            self.size[1] * 0.5 - rotated_y * scale,
        ])
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) enum EmbeddingProjector {
    TwoD(EmbeddingCanvasTransform),
    ThreeD(Embedding3dTransform),
}

impl EmbeddingProjector {
    pub(in crate::app) fn point(self, coordinates: &[f32]) -> Option<[f64; 2]> {
        match self {
            Self::TwoD(transform) => transform.point(coordinates),
            Self::ThreeD(transform) => transform.point(coordinates),
        }
    }
}

#[derive(Clone)]
pub(in crate::app) struct ImageViewState {
    descriptor: DatasetImageDescriptor,
    dataset_route: String,
    layers: ReadSignal<Vec<LayerChannelSummary>>,
    windows: ReadSignal<HashMap<(u64, usize), [f64; 2]>>,
    focus: ReadSignal<[f64; 3]>,
    zoom: ReadSignal<f64>,
    cut: ReadSignal<u32>,
    timepoint: ReadSignal<u32>,
    label_summaries: ReadSignal<Vec<LabelSummary>>,
    label_preferences: ReadSignal<HashMap<String, AnalysisLabelPreference>>,
}

impl ImageViewState {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn new(
        descriptor: DatasetImageDescriptor,
        dataset_route: String,
        layers: ReadSignal<Vec<LayerChannelSummary>>,
        windows: ReadSignal<HashMap<(u64, usize), [f64; 2]>>,
        focus: ReadSignal<[f64; 3]>,
        zoom: ReadSignal<f64>,
        cut: ReadSignal<u32>,
        timepoint: ReadSignal<u32>,
        label_summaries: ReadSignal<Vec<LabelSummary>>,
        label_preferences: ReadSignal<HashMap<String, AnalysisLabelPreference>>,
    ) -> Self {
        Self {
            descriptor,
            dataset_route,
            layers,
            windows,
            focus,
            zoom,
            cut,
            timepoint,
            label_summaries,
            label_preferences,
        }
    }

    pub(in crate::app) fn descriptor(&self) -> DatasetImageDescriptor {
        self.descriptor.clone()
    }
    pub(in crate::app) fn dataset_route(&self) -> String {
        self.dataset_route.clone()
    }
    pub(in crate::app) fn layers(&self) -> ReadSignal<Vec<LayerChannelSummary>> {
        self.layers
    }
    pub(in crate::app) fn windows(&self) -> ReadSignal<HashMap<(u64, usize), [f64; 2]>> {
        self.windows
    }
    pub(in crate::app) fn focus(&self) -> ReadSignal<[f64; 3]> {
        self.focus
    }
    pub(in crate::app) fn zoom(&self) -> ReadSignal<f64> {
        self.zoom
    }
    pub(in crate::app) fn cut(&self) -> ReadSignal<u32> {
        self.cut
    }
    pub(in crate::app) fn timepoint(&self) -> ReadSignal<u32> {
        self.timepoint
    }
    pub(in crate::app) fn label_summaries(&self) -> ReadSignal<Vec<LabelSummary>> {
        self.label_summaries
    }
    pub(in crate::app) fn label_preferences(
        &self,
    ) -> ReadSignal<HashMap<String, AnalysisLabelPreference>> {
        self.label_preferences
    }
}

#[derive(Clone)]
pub(in crate::app) struct PlanePaneController {
    pane_id: PaneId,
    plane: OrthogonalPlane,
    image: ImageViewState,
}

impl PlanePaneController {
    pub(in crate::app) fn new(
        pane_id: PaneId,
        plane: OrthogonalPlane,
        image: ImageViewState,
    ) -> Self {
        Self {
            pane_id,
            plane,
            image,
        }
    }
    pub(in crate::app) fn pane_id(&self) -> PaneId {
        self.pane_id
    }
    pub(in crate::app) fn plane(&self) -> OrthogonalPlane {
        self.plane
    }
    pub(in crate::app) fn image(&self) -> ImageViewState {
        self.image.clone()
    }
}
