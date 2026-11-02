//! Leptos-free pane layout and rendering-mode domain.

use crate::ui_capabilities::PaneCapability as PanePreset;
use newvolim_protocol::OrthogonalPlane as Plane;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewMode {
    Grid,
    Xy,
    Xz,
    Yz,
    Volume,
}

impl ViewMode {
    pub fn single_plane(self) -> Option<Plane> {
        match self {
            Self::Xy => Some(Plane::Xy),
            Self::Xz => Some(Plane::Xz),
            Self::Yz => Some(Plane::Yz),
            Self::Grid | Self::Volume => None,
        }
    }

    pub fn shows_plane(self, plane: Plane) -> bool {
        match self {
            Self::Grid => true,
            Self::Volume => false,
            single => single.single_plane() == Some(plane),
        }
    }

    pub fn shows_volume(self) -> bool {
        matches!(self, Self::Grid | Self::Volume)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaneContent {
    Slice(Plane),
    Volume3D,
    GateEditor,
    LineProfile,
    Lineage,
    TimeSeries,
    MovieEditor,
    #[allow(dead_code)]
    Empty,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PaneId(pub u8);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaneSplitId {
    GridX,
    GridY,
    Analysis,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PaneLayout {
    Leaf {
        id: PaneId,
        content: PaneContent,
    },
    Split {
        id: PaneSplitId,
        axis: SplitAxis,
        ratio: f64,
        first: Box<PaneLayout>,
        second: Box<PaneLayout>,
    },
}

impl PanePreset {
    pub fn layout(self, analysis_ratio: f64, grid_ratio: [f64; 2]) -> PaneLayout {
        let leaf = |id, content| {
            Box::new(PaneLayout::Leaf {
                id: PaneId(id),
                content,
            })
        };
        match self {
            Self::VolumeReview | Self::VolumeGate => PaneLayout::Split {
                id: PaneSplitId::GridX,
                axis: SplitAxis::Horizontal,
                ratio: grid_ratio[0],
                first: Box::new(PaneLayout::Split {
                    id: PaneSplitId::GridY,
                    axis: SplitAxis::Vertical,
                    ratio: grid_ratio[1],
                    first: leaf(0, PaneContent::Slice(Plane::Xy)),
                    second: leaf(1, PaneContent::Slice(Plane::Xz)),
                }),
                second: Box::new(PaneLayout::Split {
                    id: PaneSplitId::GridY,
                    axis: SplitAxis::Vertical,
                    ratio: grid_ratio[1],
                    first: leaf(2, PaneContent::Slice(Plane::Yz)),
                    second: leaf(
                        3,
                        if self == Self::VolumeGate {
                            PaneContent::GateEditor
                        } else {
                            PaneContent::Volume3D
                        },
                    ),
                }),
            },
            Self::TwoDReview => *leaf(0, PaneContent::Slice(Plane::Xy)),
            Self::TwoDGate => split(
                PaneContent::Slice(Plane::Xy),
                PaneContent::GateEditor,
                SplitAxis::Horizontal,
                analysis_ratio,
            ),
            Self::TwoDProfile => split(
                PaneContent::Slice(Plane::Xy),
                PaneContent::LineProfile,
                SplitAxis::Vertical,
                analysis_ratio,
            ),
            Self::TwoDLineage => split(
                PaneContent::Slice(Plane::Xy),
                PaneContent::Lineage,
                SplitAxis::Horizontal,
                analysis_ratio,
            ),
            Self::TwoDSeries => split(
                PaneContent::Slice(Plane::Xy),
                PaneContent::TimeSeries,
                SplitAxis::Horizontal,
                analysis_ratio,
            ),
            Self::VolumeMovie | Self::TwoDMovie => split(
                if self == Self::VolumeMovie {
                    PaneContent::Volume3D
                } else {
                    PaneContent::Slice(Plane::Xy)
                },
                PaneContent::MovieEditor,
                SplitAxis::Horizontal,
                analysis_ratio,
            ),
        }
    }
}

fn split(first: PaneContent, second: PaneContent, axis: SplitAxis, ratio: f64) -> PaneLayout {
    PaneLayout::Split {
        id: PaneSplitId::Analysis,
        axis,
        ratio,
        first: Box::new(PaneLayout::Leaf {
            id: PaneId(0),
            content: first,
        }),
        second: Box::new(PaneLayout::Leaf {
            id: PaneId(1),
            content: second,
        }),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Renderer {
    Server,
    Browser,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_has_a_headless_layout() {
        for preset in [
            PanePreset::VolumeReview,
            PanePreset::VolumeGate,
            PanePreset::VolumeMovie,
            PanePreset::TwoDReview,
            PanePreset::TwoDGate,
            PanePreset::TwoDProfile,
            PanePreset::TwoDLineage,
            PanePreset::TwoDSeries,
            PanePreset::TwoDMovie,
        ] {
            let _ = preset.layout(0.5, [0.5, 0.5]);
        }
    }
}
