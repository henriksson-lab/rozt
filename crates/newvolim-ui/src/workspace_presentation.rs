//! Leptos-free pane layout and rendering-mode domain.

use crate::ui_capabilities::PaneCapability as PanePreset;
use newvolim_protocol::OrthogonalPlane as Plane;
use std::collections::HashSet;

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
    Spectrum,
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

/// Apply per-slot content choices (slot = leaf `PaneId`) to a grid layout. Only plane and 3D
/// leaves are replaceable; at most one leaf shows the 3D view: an explicit 3D choice wins over a
/// default 3D leaf, which then shows XY instead.
pub fn apply_slot_contents(
    layout: &mut PaneLayout,
    contents: [Option<newvolim_protocol::PaneSlotContent>; 4],
) {
    use newvolim_protocol::PaneSlotContent;
    let chosen_volume = contents
        .iter()
        .position(|content| *content == Some(PaneSlotContent::Volume));
    fn walk(
        layout: &mut PaneLayout,
        contents: &[Option<newvolim_protocol::PaneSlotContent>; 4],
        chosen_volume: Option<usize>,
    ) {
        match layout {
            PaneLayout::Split { first, second, .. } => {
                walk(first, contents, chosen_volume);
                walk(second, contents, chosen_volume);
            }
            PaneLayout::Leaf { id, content } => {
                if !matches!(content, PaneContent::Slice(_) | PaneContent::Volume3D) {
                    return;
                }
                let slot = usize::from(id.0);
                match contents.get(slot).copied().flatten() {
                    Some(choice) => {
                        if choice == PaneSlotContent::Spectrum {
                            *content = PaneContent::Spectrum;
                            return;
                        }
                        *content = match choice.plane() {
                            Some(plane) => PaneContent::Slice(plane),
                            None if chosen_volume == Some(slot) => PaneContent::Volume3D,
                            None => PaneContent::Slice(Plane::Xy),
                        }
                    }
                    None if *content == PaneContent::Volume3D && chosen_volume.is_some() => {
                        *content = PaneContent::Slice(Plane::Xy)
                    }
                    None => {}
                }
            }
        }
    }
    walk(layout, &contents, chosen_volume);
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

/// Presentation backend assigned to one pane by an atomic workspace layout. The layout is shared
/// authority even though WebGL2 and WebGPU require distinct canvas contexts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaneSurfaceBackend {
    SharedWebGl2dViewport,
    ServerVolumeFrame,
    BrowserWebGpuVolume,
    DomPanel,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PaneSurfaceRect {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl PaneSurfaceRect {
    pub fn contains(self, point: [u32; 2]) -> bool {
        point[0] >= self.left
            && point[1] >= self.top
            && point[0] < self.left.saturating_add(self.width)
            && point[1] < self.top.saturating_add(self.height)
    }

    pub fn visible(self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub fn fits(self, extent: [u32; 2]) -> bool {
        self.left.saturating_add(self.width) <= extent[0]
            && self.top.saturating_add(self.height) <= extent[1]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaneSurface {
    pub id: PaneId,
    pub content: PaneContent,
    pub backend: PaneSurfaceBackend,
    pub rect: PaneSurfaceRect,
    pub z_order: u16,
}

/// A complete pane/surface assignment published as one revision. Consumers never combine pane
/// rectangles from one layout revision with canvas/backend state from another.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceSurfaceLayout {
    pub revision: u64,
    pub extent: [u32; 2],
    pub panes: Vec<PaneSurface>,
}

impl WorkspaceSurfaceLayout {
    pub fn new(
        revision: u64,
        extent: [u32; 2],
        layout: &PaneLayout,
        volume_renderer: Renderer,
    ) -> Self {
        let mut panes = Vec::new();
        collect_surfaces(
            layout,
            PaneSurfaceRect {
                left: 0,
                top: 0,
                width: extent[0],
                height: extent[1],
            },
            volume_renderer,
            &mut panes,
        );
        Self {
            revision,
            extent,
            panes,
        }
    }

    pub fn pane(&self, id: PaneId) -> Option<&PaneSurface> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    pub fn pane_at(&self, point: [u32; 2]) -> Option<&PaneSurface> {
        self.panes
            .iter()
            .filter(|pane| pane.rect.contains(point))
            .max_by_key(|pane| pane.z_order)
    }

    /// Build a layout from one atomic browser measurement. Unlike `new`, this does not infer
    /// rectangles from split ratios: it preserves the exact pane/surface rectangles produced by
    /// CSS layout, including docks, split gaps and device-pixel rounding.
    pub fn from_measured(
        revision: u64,
        extent: [u32; 2],
        panes: Vec<PaneSurface>,
    ) -> Result<Self, WorkspaceSurfaceLayoutError> {
        let mut ids = HashSet::new();
        for pane in &panes {
            if !ids.insert(pane.id) {
                return Err(WorkspaceSurfaceLayoutError::DuplicatePane(pane.id));
            }
            if !pane.rect.fits(extent) {
                return Err(WorkspaceSurfaceLayoutError::OutsideWorkspace {
                    pane: pane.id,
                    rect: pane.rect,
                    extent,
                });
            }
        }
        Ok(Self {
            revision,
            extent,
            panes,
        })
    }

    /// Presentation equality deliberately excludes `revision`; publishers increment the revision
    /// only when this payload changes.
    pub fn same_presentation(&self, other: &Self) -> bool {
        self.extent == other.extent && self.panes == other.panes
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceSurfaceLayoutError {
    DuplicatePane(PaneId),
    OutsideWorkspace {
        pane: PaneId,
        rect: PaneSurfaceRect,
        extent: [u32; 2],
    },
}

fn collect_surfaces(
    layout: &PaneLayout,
    rect: PaneSurfaceRect,
    volume_renderer: Renderer,
    panes: &mut Vec<PaneSurface>,
) {
    match layout {
        PaneLayout::Leaf { id, content } => panes.push(PaneSurface {
            id: *id,
            content: *content,
            backend: match content {
                PaneContent::Slice(_) => PaneSurfaceBackend::SharedWebGl2dViewport,
                PaneContent::Volume3D if volume_renderer == Renderer::Browser => {
                    PaneSurfaceBackend::BrowserWebGpuVolume
                }
                PaneContent::Volume3D => PaneSurfaceBackend::ServerVolumeFrame,
                _ => PaneSurfaceBackend::DomPanel,
            },
            rect,
            z_order: panes.len() as u16,
        }),
        PaneLayout::Split {
            axis,
            ratio,
            first,
            second,
            ..
        } => {
            let ratio = ratio.clamp(0.0, 1.0);
            let (first_rect, second_rect) = match axis {
                SplitAxis::Horizontal => {
                    let first_width = (f64::from(rect.width) * ratio).round() as u32;
                    (
                        PaneSurfaceRect {
                            width: first_width,
                            ..rect
                        },
                        PaneSurfaceRect {
                            left: rect.left.saturating_add(first_width),
                            width: rect.width.saturating_sub(first_width),
                            ..rect
                        },
                    )
                }
                SplitAxis::Vertical => {
                    let first_height = (f64::from(rect.height) * ratio).round() as u32;
                    (
                        PaneSurfaceRect {
                            height: first_height,
                            ..rect
                        },
                        PaneSurfaceRect {
                            top: rect.top.saturating_add(first_height),
                            height: rect.height.saturating_sub(first_height),
                            ..rect
                        },
                    )
                }
            };
            collect_surfaces(first, first_rect, volume_renderer, panes);
            collect_surfaces(second, second_rect, volume_renderer, panes);
        }
    }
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

    #[test]
    fn surface_layout_assigns_non_overlapping_backends_atomically() {
        let tree = PanePreset::VolumeReview.layout(0.5, [0.5, 0.5]);
        let layout = WorkspaceSurfaceLayout::new(7, [1001, 801], &tree, Renderer::Browser);
        assert_eq!(layout.revision, 7);
        assert_eq!(layout.panes.len(), 4);
        assert_eq!(
            layout.pane(PaneId(0)).unwrap().backend,
            PaneSurfaceBackend::SharedWebGl2dViewport
        );
        assert_eq!(
            layout.pane(PaneId(3)).unwrap().backend,
            PaneSurfaceBackend::BrowserWebGpuVolume
        );
        for y in 0..801 {
            for x in 0..1001 {
                assert_eq!(
                    layout
                        .panes
                        .iter()
                        .filter(|pane| pane.rect.contains([x, y]))
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn surface_layout_routes_input_using_the_same_rectangles() {
        let tree = PanePreset::TwoDGate.layout(0.25, [0.5, 0.5]);
        let layout = WorkspaceSurfaceLayout::new(1, [800, 400], &tree, Renderer::Server);
        assert_eq!(layout.pane_at([10, 20]).unwrap().id, PaneId(0));
        assert_eq!(layout.pane_at([799, 20]).unwrap().id, PaneId(1));
        assert!(layout.pane_at([800, 20]).is_none());
    }

    #[test]
    fn measured_layout_preserves_backend_rect_and_visibility_atomically() {
        let panes = vec![
            PaneSurface {
                id: PaneId(0),
                content: PaneContent::Slice(Plane::Xy),
                backend: PaneSurfaceBackend::SharedWebGl2dViewport,
                rect: PaneSurfaceRect {
                    left: 0,
                    top: 0,
                    width: 610,
                    height: 480,
                },
                z_order: 0,
            },
            PaneSurface {
                id: PaneId(1),
                content: PaneContent::Volume3D,
                backend: PaneSurfaceBackend::BrowserWebGpuVolume,
                rect: PaneSurfaceRect {
                    left: 611,
                    top: 0,
                    width: 0,
                    height: 480,
                },
                z_order: 1,
            },
        ];
        let first = WorkspaceSurfaceLayout::from_measured(41, [611, 480], panes).unwrap();
        assert!(first.pane(PaneId(0)).unwrap().rect.visible());
        assert!(!first.pane(PaneId(1)).unwrap().rect.visible());

        let mut changed = first.clone();
        changed.revision = 42;
        changed.panes[1].backend = PaneSurfaceBackend::ServerVolumeFrame;
        changed.panes[1].rect.left = 400;
        changed.panes[1].rect.width = 211;
        assert!(!first.same_presentation(&changed));
        assert_eq!(changed.revision, 42);
        assert!(changed.pane(PaneId(1)).unwrap().rect.visible());
    }

    #[test]
    fn measured_layout_rejects_duplicate_and_outside_panes() {
        let pane = PaneSurface {
            id: PaneId(7),
            content: PaneContent::Slice(Plane::Xz),
            backend: PaneSurfaceBackend::SharedWebGl2dViewport,
            rect: PaneSurfaceRect {
                left: 90,
                top: 0,
                width: 11,
                height: 10,
            },
            z_order: 0,
        };
        assert!(matches!(
            WorkspaceSurfaceLayout::from_measured(1, [100, 10], vec![pane]),
            Err(WorkspaceSurfaceLayoutError::OutsideWorkspace {
                pane: PaneId(7),
                ..
            })
        ));
        let mut inside = pane;
        inside.rect.width = 10;
        assert_eq!(
            WorkspaceSurfaceLayout::from_measured(1, [100, 10], vec![inside, inside]),
            Err(WorkspaceSurfaceLayoutError::DuplicatePane(PaneId(7)))
        );
    }
}

#[cfg(test)]
mod slot_content_tests {
    use super::*;
    use newvolim_protocol::PaneSlotContent;

    fn leaves(layout: &PaneLayout, out: &mut Vec<(u8, PaneContent)>) {
        match layout {
            PaneLayout::Leaf { id, content } => out.push((id.0, *content)),
            PaneLayout::Split { first, second, .. } => {
                leaves(first, out);
                leaves(second, out);
            }
        }
    }

    #[test]
    fn slot_choices_replace_grid_leaves_and_keep_a_single_volume() {
        let mut layout = PanePreset::VolumeReview.layout(0.5, [0.5, 0.5]);
        apply_slot_contents(
            &mut layout,
            [None, Some(PaneSlotContent::Volume), Some(PaneSlotContent::Xy), None],
        );
        let mut found = Vec::new();
        leaves(&layout, &mut found);
        found.sort_by_key(|(id, _)| *id);
        assert_eq!(
            found,
            vec![
                (0, PaneContent::Slice(Plane::Xy)),
                (1, PaneContent::Volume3D),
                (2, PaneContent::Slice(Plane::Xy)),
                // The default 3D slot yields to the explicit choice.
                (3, PaneContent::Slice(Plane::Xy)),
            ]
        );
    }
}
