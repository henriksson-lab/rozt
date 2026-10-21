//! The page: session state, the server connection, and the components.
//!
//! Layout follows `omezarr_viewers-rs`: a tab strip, then the viewer shell (floating tool
//! strip, the 2×2 grid of XY / XZ / YZ slices and the orientation box — or one pane alone —
//! axis sliders, a status line) beside a sidebar of layer cards. All state is a set of signals
//! in [`Session`], and every server interaction is latest-only: while a frame is in flight a
//! newer camera or crosshair only marks the kind dirty, and the reply triggers the next
//! request, so the page never queues more work than the renderer can drain.

use std::fmt::Write as _;
use std::rc::Rc;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};

use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_scene::qupath::{self, Annotation, Geometry, ObjectType, Plane as AnnotationPlane};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::api::*;
use crate::cube::CubeView;

mod proofread;
mod ribbon;
mod tracking_view;
use crate::overlay_colors::assign_distinct_colors;
use proofread::{ProofContext, ProofreadState};
use ribbon::Ribbon;
use tracking_view::{
    is_identity_column, GateScopeControls, LineagePanel, SeriesState, TimeSeriesPanel,
    TrackSelection, TrackingControls, TrailSettings, TrailSpan,
};

const MAX_FRAME_SIDE: u32 = 4096;
const ZOOM_RANGE: (f32, f32) = (0.25, 4.0);
const INTERACTION_SETTLE_MS: u32 = 180;

#[wasm_bindgen]
extern "C" {
    /// `scene-webgpu.js`: one pass of the scene shader over packed inputs; resolves to
    /// `{ output, requests }`.
    #[wasm_bindgen(js_namespace = ["window", "newvolimSceneWebGpu"], js_name = dispatch, catch)]
    async fn scene_webgpu_dispatch(
        pages: js_sys::Array,
        scene_data: js_sys::Uint32Array,
        rays: js_sys::Uint32Array,
        params: js_sys::Uint32Array,
        request_capacity: u32,
        output_words: u32,
        workgroups: u32,
    ) -> Result<JsValue, JsValue>;
    /// `scene-webgpu.js`: blit RGBA bytes to the canvas.
    #[wasm_bindgen(js_namespace = ["window", "newvolimSceneWebGpu"], js_name = present, catch)]
    async fn scene_webgpu_present(
        canvas: &web_sys::HtmlCanvasElement,
        rgba: js_sys::Uint8ClampedArray,
        width: u32,
        height: u32,
    ) -> Result<(), JsValue>;
}

/// The chunk cache the browser renderer keeps across camera moves: 64 M words, 256 MiB.
const CHUNK_CACHE_WORDS: usize = 64 * 1024 * 1024;
/// Chunks per request to the chunk route (the server's bound).
const CHUNKS_PER_REQUEST: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewMode {
    Grid,
    Xy,
    Xz,
    Yz,
    Volume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspacePage {
    Datasets,
    Plates,
    Analysis,
    Jobs,
    Dataset,
}

const ANALYSIS_WORKSPACE_CACHE_VERSION: u32 = 1;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnalysisWorkspaceCache {
    version: u32,
    collection_id: String,
    #[serde(default)]
    predicates: Vec<CollectionRangePredicate>,
    #[serde(default)]
    color_column: Option<String>,
    #[serde(default)]
    histogram_column: Option<String>,
    #[serde(default)]
    selected_objects: Vec<ObjectRef>,
    #[serde(default)]
    axes: Vec<String>,
    #[serde(default)]
    view_3d: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlateDisplayMode {
    None,
    Layout,
    Miniatures,
    Detections,
    Tracks,
    Statistics,
    Qc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanePreset {
    VolumeReview,
    VolumeGate,
    VolumeMovie,
    TwoDReview,
    TwoDGate,
    TwoDProfile,
    /// XY beside the lineage tree of the selected track.
    TwoDLineage,
    /// XY beside measurements over time.
    TwoDSeries,
    TwoDMovie,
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
    #[allow(dead_code)] // Reserved for user-created panes in the authoritative split tree.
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
    fn layout(self, analysis_ratio: f64, grid_ratio: [f64; 2]) -> PaneLayout {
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
            Self::TwoDGate => PaneLayout::Split {
                id: PaneSplitId::Analysis,
                axis: SplitAxis::Horizontal,
                ratio: analysis_ratio,
                first: leaf(0, PaneContent::Slice(Plane::Xy)),
                second: leaf(1, PaneContent::GateEditor),
            },
            Self::TwoDProfile => PaneLayout::Split {
                id: PaneSplitId::Analysis,
                axis: SplitAxis::Vertical,
                ratio: analysis_ratio,
                first: leaf(0, PaneContent::Slice(Plane::Xy)),
                second: leaf(1, PaneContent::LineProfile),
            },
            Self::TwoDLineage => PaneLayout::Split {
                id: PaneSplitId::Analysis,
                axis: SplitAxis::Horizontal,
                ratio: analysis_ratio,
                first: leaf(0, PaneContent::Slice(Plane::Xy)),
                second: leaf(1, PaneContent::Lineage),
            },
            Self::TwoDSeries => PaneLayout::Split {
                id: PaneSplitId::Analysis,
                axis: SplitAxis::Horizontal,
                ratio: analysis_ratio,
                first: leaf(0, PaneContent::Slice(Plane::Xy)),
                second: leaf(1, PaneContent::TimeSeries),
            },
            Self::VolumeMovie | Self::TwoDMovie => PaneLayout::Split {
                id: PaneSplitId::Analysis,
                axis: SplitAxis::Horizontal,
                ratio: analysis_ratio,
                first: leaf(
                    0,
                    if self == Self::VolumeMovie {
                        PaneContent::Volume3D
                    } else {
                        PaneContent::Slice(Plane::Xy)
                    },
                ),
                second: leaf(1, PaneContent::MovieEditor),
            },
        }
    }
}

impl ViewMode {
    /// The one slice plane shown alone, if this mode is a single slice.
    pub fn single_plane(self) -> Option<Plane> {
        match self {
            ViewMode::Xy => Some(Plane::Xy),
            ViewMode::Xz => Some(Plane::Xz),
            ViewMode::Yz => Some(Plane::Yz),
            ViewMode::Grid | ViewMode::Volume => None,
        }
    }
    pub fn shows_plane(self, plane: Plane) -> bool {
        match self {
            ViewMode::Grid => true,
            ViewMode::Volume => false,
            single => single.single_plane() == Some(plane),
        }
    }
    pub fn shows_volume(self) -> bool {
        matches!(self, ViewMode::Grid | ViewMode::Volume)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Renderer {
    Server,
    Browser,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnnotationTool {
    Pan,
    Select,
    Point,
    Rectangle,
    Ellipse,
    Polygon,
    FreehandRegion,
    Polyline,
    FreehandLine,
    Profile,
    SamArea,
    SamPositive,
    SamNegative,
    SamBox,
    SamPolygon,
    SamBrushAdd,
    SamBrushSubtract,
    SamBrushErase,
    SamCorrectionAdd,
    SamCorrectionRemove,
    SamCorrectionPick,
}

fn is_sam_brush_tool(tool: AnnotationTool) -> bool {
    matches!(
        tool,
        AnnotationTool::SamBrushAdd
            | AnnotationTool::SamBrushSubtract
            | AnnotationTool::SamBrushErase
            | AnnotationTool::SamCorrectionAdd
            | AnnotationTool::SamCorrectionRemove
            | AnnotationTool::SamCorrectionPick
    )
}

fn is_sam_tool(tool: AnnotationTool) -> bool {
    matches!(
        tool,
        AnnotationTool::SamArea
            | AnnotationTool::SamPositive
            | AnnotationTool::SamNegative
            | AnnotationTool::SamBox
            | AnnotationTool::SamPolygon
            | AnnotationTool::SamBrushAdd
            | AnnotationTool::SamBrushSubtract
            | AnnotationTool::SamBrushErase
            | AnnotationTool::SamCorrectionAdd
            | AnnotationTool::SamCorrectionRemove
            | AnnotationTool::SamCorrectionPick
    )
}

#[derive(Clone)]
struct AnnotationViewStyle {
    class: String,
    class_color: [u8; 3],
    object_type: ObjectType,
    stroke_width: Option<f64>,
    dense_region: bool,
    filter: Option<String>,
    world_radius: bool,
    radius: f64,
    class_radii: HashMap<String, f64>,
    filled: bool,
    color_by_class: bool,
    opacity: f64,
    point_size: f64,
    slab: f64,
}

impl Default for AnnotationViewStyle {
    fn default() -> Self {
        Self {
            class: String::new(),
            class_color: [51, 230, 255],
            object_type: ObjectType::Annotation,
            stroke_width: None,
            dense_region: false,
            filter: None,
            world_radius: false,
            radius: 20.0,
            class_radii: HashMap::new(),
            filled: false,
            color_by_class: false,
            opacity: 0.95,
            point_size: 11.0,
            slab: 8.0,
        }
    }
}

impl AnnotationTool {
    fn label(self) -> &'static str {
        match self {
            Self::Pan => "Pan",
            Self::Select => "Select",
            Self::Point => "Point",
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Polygon => "Polygon",
            Self::FreehandRegion => "Freehand region",
            Self::Polyline => "Polyline",
            Self::FreehandLine => "Freehand line",
            Self::Profile => "Line profile",
            Self::SamArea => "Draw SAM work area",
            Self::SamPositive => "SAM positive point",
            Self::SamNegative => "SAM negative point",
            Self::SamBox => "SAM box",
            Self::SamPolygon => "SAM polygon label",
            Self::SamBrushAdd => "SAM label brush add",
            Self::SamBrushSubtract => "SAM label brush subtract",
            Self::SamBrushErase => "SAM label brush erase",
            Self::SamCorrectionAdd => "Paint label",
            Self::SamCorrectionRemove => "Erase label",
            Self::SamCorrectionPick => "Pick and paint label",
        }
    }
}

fn annotation_tool_icon(tool: AnnotationTool) -> AnyView {
    match tool {
        AnnotationTool::Pan => view! { <span class="tool-glyph">"✋"</span> }.into_any(),
        AnnotationTool::Select => view! { <span class="tool-glyph">"⌖"</span> }.into_any(),
        AnnotationTool::Point => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><circle cx="10" cy="10" r="3"/></svg>
        }.into_any(),
        AnnotationTool::Rectangle => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><rect x="4" y="5" width="12" height="10" rx="1"/></svg>
        }.into_any(),
        AnnotationTool::Ellipse => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><ellipse cx="10" cy="10" rx="7" ry="5"/></svg>
        }.into_any(),
        AnnotationTool::Polygon => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><path d="M10 2.5 L17 7 L14.5 16 L5.5 16 L3 7 Z"/></svg>
        }.into_any(),
        AnnotationTool::FreehandRegion => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><path d="M3 13 C2 9 5 5 8 7 C11 9 12 3 16 5 C19 8 17 14 13 16 C9 18 4 16 3 13 Z"/></svg>
        }.into_any(),
        AnnotationTool::Polyline => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><path d="M2 16 L7 7 L11 12 L18 3"/></svg>
        }.into_any(),
        AnnotationTool::FreehandLine => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><path d="M3 13 C2 9 5 5 8 7 C11 9 12 3 16 5 C18 7 18 10 17 12"/></svg>
        }.into_any(),
        AnnotationTool::Profile => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20">
                <path d="M3 5 V15 M17 5 V15 M3 10 H17 M6 8 V12 M10 8 V12 M14 8 V12"/>
            </svg>
        }.into_any(),
        AnnotationTool::SamArea => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><rect x="2.5" y="3" width="15" height="14" rx="1"/><path d="M2.5 7 V3 H6 M14 3 H17.5 V7 M17.5 13 V17 H14 M6 17 H2.5 V13"/></svg>
        }.into_any(),
        AnnotationTool::SamPositive => view! { <span class="sam-point positive">"+"</span> }.into_any(),
        AnnotationTool::SamNegative => view! { <span class="sam-point negative">"−"</span> }.into_any(),
        AnnotationTool::SamBox => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><rect x="3" y="4" width="14" height="12" rx="1"/></svg>
        }.into_any(),
        AnnotationTool::SamPolygon => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><path d="M10 2.5 L17 7 L14.5 16 L5.5 16 L3 7 Z"/></svg>
        }.into_any(),
        AnnotationTool::SamBrushAdd => view! { <span class="tool-glyph">"✎+"</span> }.into_any(),
        AnnotationTool::SamBrushSubtract => view! { <span class="tool-glyph">"✎−"</span> }.into_any(),
        AnnotationTool::SamBrushErase => view! { <span class="tool-glyph">"⌫"</span> }.into_any(),
        AnnotationTool::SamCorrectionAdd => view! { <span class="tool-glyph">"●+"</span> }.into_any(),
        AnnotationTool::SamCorrectionRemove => view! { <span class="tool-glyph">"●−"</span> }.into_any(),
        AnnotationTool::SamCorrectionPick => view! { <span class="tool-glyph">"◉"</span> }.into_any(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub orientation: [f32; 4],
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            orientation: [0.0, 0.0, 0.0, 1.0],
            zoom: 1.0,
        }
    }
}

fn quaternion_product(left: [f32; 4], right: [f32; 4]) -> [f32; 4] {
    let [lx, ly, lz, lw] = left;
    let [rx, ry, rz, rw] = right;
    let value = [
        lw * rx + lx * rw + ly * rz - lz * ry,
        lw * ry - lx * rz + ly * rw + lz * rx,
        lw * rz + lx * ry - ly * rx + lz * rw,
        lw * rw - lx * rx - ly * ry - lz * rz,
    ];
    let norm = value.iter().map(|part| part * part).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        value.map(|part| part / norm)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slices {
    pub images: PerPlane<String>,
    pub viewport: bool,
    pub capture: OrthogonalCapture,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineProfileView {
    pub plane: Plane,
    pub line: [[f64; 2]; 2],
    pub level: u32,
    pub response: Option<LineProfileResponse>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GateEditorState {
    pub object_name: String,
    pub kind: GatePlotKind,
    pub x: String,
    pub y: Option<String>,
    pub color: Option<String>,
    pub lut: MeasurementLut,
    pub gate: GateDefinition,
    pub response: Option<GatePlotResponse>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MeasurementLut {
    #[default]
    Viridis,
    Cividis,
    Magma,
    BlueOrange,
    Grayscale,
}

impl MeasurementLut {
    fn from_id(value: &str) -> Self {
        match value {
            "cividis" => Self::Cividis,
            "magma" => Self::Magma,
            "blue-orange" => Self::BlueOrange,
            "grayscale" => Self::Grayscale,
            _ => Self::Viridis,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjectContextMenu {
    pub client: [i32; 2],
    pub object_name: String,
    pub id: u64,
    pub toggled: bool,
    pub centroid: [f64; 3],
    pub label_only: bool,
    /// Proofreading commands, when the label has a segment map.
    pub proof: Option<ProofContext>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SamAreaContextMenu {
    pub client: [i32; 2],
    pub id: String,
    pub name: String,
    /// Point in the active area's prompt vector hit by this right click. `None` means the area
    /// rectangle itself was hit.
    pub point_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LabelUiState {
    pub summary: LabelSummary,
    /// Kept with the layer so periodic review refreshes do not collapse its controls.
    pub expanded: bool,
    pub visible: bool,
    pub opacity: f64,
    /// Identity domain used for deterministic label colors; `None` uses the display domain.
    pub color_domain: Option<ngff_label_map::DomainId>,
    pub outline: bool,
    /// Draw the boundary of the label currently beneath the pointer without outlining every ID.
    pub hover_outline: bool,
    /// Tint source fragments and draw their internal seams for this label layer.
    pub show_fragments: bool,
    pub isolate: bool,
    /// Render every nonzero identity from this label layer in the 3D pane.
    pub show_all_3d: bool,
    pub all_3d_surface_only: bool,
    pub all_3d_excludes_volume_boundary: bool,
    pub shade_all_3d: bool,
    /// Render the selected mask's sampled voxel surface in the 3D pane.
    pub highlight_selected_3d: bool,
    /// Custom RGB colour for selected labels in 3D. `None` uses each identity's label colour.
    pub selected_3d_color: Option<[u8; 3]>,
    /// Colour the sampled surface using normals derived from the mask boundary.
    pub shade_selected_3d: bool,
    /// Hide intensity volume rendering while this selected surface is enabled.
    pub selected_surface_only: bool,
    pub selected_surface_excludes_volume_boundary: bool,
    /// Most recently selected identity; mask editing commands operate on this one.
    pub selected: Option<LabelInspection>,
    /// Other identities retained by Shift-click selection.
    pub additional_selected: Vec<LabelInspection>,
    pub review: Option<ReviewSummary>,
    pub toggled_only: bool,
    /// The fragment -> segment map's status; `None` until fetched.
    pub segment_map: Option<SegmentMapStatus>,
    /// The merge tool's progress, when it is active.
    pub merge_pick: Option<MergePick>,
}

impl LabelUiState {
    fn selections(&self) -> impl Iterator<Item = &LabelInspection> {
        self.additional_selected.iter().chain(self.selected.iter())
    }

    fn select_inspection(&mut self, value: LabelInspection, additive: bool) {
        if value.id == 0 {
            if !additive {
                self.selected = None;
                self.additional_selected.clear();
            }
            return;
        }
        if !additive {
            self.selected = Some(value);
            self.additional_selected.clear();
            return;
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected.id == value.id)
        {
            self.selected = self.additional_selected.pop();
        } else if let Some(index) = self
            .additional_selected
            .iter()
            .position(|selected| selected.id == value.id)
        {
            self.additional_selected.remove(index);
        } else {
            if let Some(previous) = self.selected.replace(value) {
                self.additional_selected.push(previous);
            }
        }
    }

    fn selection_variants(&self) -> Vec<Self> {
        self.selections()
            .cloned()
            .map(|selected| {
                let mut layer = self.clone();
                layer.selected = Some(selected);
                layer.additional_selected.clear();
                layer
            })
            .collect()
    }
}

/// The two clicks of the segment merge tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePick {
    /// Waiting for the first segment.
    First,
    /// The first segment was picked; the next click names the one to merge it with.
    Second(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjectUiState {
    pub summary: ObjectSummary,
    pub expanded: bool,
    pub visible: bool,
    pub color: [u8; 3],
    pub opacity: f64,
    pub size: f64,
    pub slab: f64,
    pub color_by: Option<usize>,
    /// Numeric column of voxel counts that sizes 3D markers as spheres (radius ∝ ∛count).
    pub size_by: Option<usize>,
    pub filters: Vec<Option<[f64; 2]>>,
    /// Colour `color_by` as categories (hashed like label ids) instead of on a ramp.
    pub categorical: bool,
    /// Independently queried points and density state for each orthogonal pane.
    pub plane_points: PerPlane<Vec<ObjectPoint>>,
    pub plane_totals: PerPlane<usize>,
    pub plane_too_dense: PerPlane<bool>,
    /// Each point set is a deterministic sample of its plane's total when true.
    pub plane_decimated: PerPlane<bool>,
    pub selected: Option<serde_json::Value>,
    /// Restrict all 3D object overlays to this layer's selected identity.
    pub isolate_selected_3d: bool,
    pub review: Option<ReviewSummary>,
    pub display_mode: ObjectDisplayMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectDisplayMode {
    All,
    Toggled,
    Gated,
}

fn selected_object_id(layer: &ObjectUiState) -> Option<u64> {
    let selected = layer.selected.as_ref()?;
    let value = layer
        .summary
        .identity_column
        .as_deref()
        .and_then(|column| selected.get(column))
        .or_else(|| selected.get("id"))
        .or_else(|| selected.get("label_id"))?;
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeasurementUiState {
    pub summary: MeasurementSummary,
    pub expanded: bool,
    pub color_by: Option<usize>,
    pub filter: Option<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrthogonalCapture {
    pub focus_xyz: [f64; 3],
    pub zooms: [f64; 3],
    pub pane_size: [u32; 2],
    pub crosshair_xyz: [u32; 3],
    pub timepoint: u32,
    pub tile_generation: u64,
    /// Whether focus/crosshair came from an initialized client view. When false, the server
    /// chooses the initial navigation coordinates and the reply becomes authoritative.
    pub navigation_seeded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingOrthogonalRequest {
    request_id: u64,
    capture: OrthogonalCapture,
}

#[derive(Clone, Debug, PartialEq)]
struct SliceTilePlacement {
    src: String,
    source_x: u32,
    source_y: u32,
    source_width: u32,
    source_height: u32,
}

#[derive(Clone, Debug, PartialEq)]
struct SliceTileSet {
    /// Image identity excluding viewport and pyramid level, which may reuse old pixels.
    content_key: TileContentKey,
    level: usize,
    tiles: Vec<SliceTilePlacement>,
}

#[derive(Clone, Debug, PartialEq)]
struct LabelTileSet {
    name: String,
    key: String,
    /// Label identity excluding viewport and pyramid level.
    content_key: TileContentKey,
    level: usize,
    level_shape: [u32; 3],
    tiles: Vec<SliceTilePlacement>,
}

#[derive(Clone)]
struct LabelTileReviewStyle {
    objects: String,
    toggled_only: bool,
    revision: u64,
    gate: Option<GateDefinition>,
    highlight_gate: Option<GateDefinition>,
}

fn label_tile_measurement_style(
    session: Session,
    layer: &LabelUiState,
) -> Option<(String, usize, [f64; 2])> {
    session
        .measurement_tables
        .get()
        .into_iter()
        .find(|table| {
            table.color_by.is_some()
                && table
                    .summary
                    .region
                    .as_deref()
                    .is_none_or(|region| region == layer.summary.name)
        })
        .and_then(|table| {
            let column = table.color_by?;
            let range = table
                .filter
                .or_else(|| table.summary.columns.get(column)?.range)?;
            Some((table.summary.name, column, range))
        })
}

fn label_tile_review_style(session: Session, layer: &LabelUiState) -> Option<LabelTileReviewStyle> {
    let paired_objects = session
        .segmentations
        .get()
        .into_iter()
        .find(|result| result.label.as_deref() == Some(&layer.summary.name))
        .and_then(|result| result.objects);
    session
        .object_layers
        .get()
        .into_iter()
        .find(|objects| Some(&objects.summary.name) == paired_objects.as_ref())
        .and_then(|objects| {
            objects.review.map(|review| {
                let current_gate = session
                    .gate_editor
                    .get()
                    .filter(|editor| editor.object_name == objects.summary.name)
                    .map(|editor| editor.gate);
                let gate = (objects.display_mode == ObjectDisplayMode::Gated)
                    .then(|| current_gate.clone())
                    .flatten();
                let highlight_gate = (objects.display_mode != ObjectDisplayMode::Gated)
                    .then_some(current_gate)
                    .flatten();
                LabelTileReviewStyle {
                    objects: objects.summary.name,
                    toggled_only: objects.display_mode == ObjectDisplayMode::Toggled,
                    revision: review.revision,
                    gate,
                    highlight_gate,
                }
            })
        })
        .or_else(|| {
            layer.review.clone().map(|review| LabelTileReviewStyle {
                objects: format!("@label:{}", layer.summary.name),
                toggled_only: layer.toggled_only,
                revision: review.revision,
                gate: None,
                highlight_gate: None,
            })
        })
}

/// Semantic identity of pixels in a progressive plane-tile layer. Viewport bounds and pyramid
/// level are deliberately absent because those transitions may reproject pixels. Every field
/// that can change pixel values is mandatory.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TileContentKey {
    dataset: String,
    source: String,
    plane: Plane,
    cut: u32,
    timepoint: u32,
    render_generation: u64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DatasetResourceKey {
    dataset_id: String,
    source_revision: String,
}

#[derive(Clone)]
struct DatasetResource {
    descriptor: DatasetImageDescriptor,
    loaded_tiles: HashMap<String, u64>,
    last_used: u64,
}

#[derive(Default)]
struct DatasetResourcePool {
    resources: HashMap<DatasetResourceKey, DatasetResource>,
    current_by_dataset: HashMap<String, DatasetResourceKey>,
    clock: u64,
}

#[derive(Clone)]
struct PendingImageView {
    dataset: String,
    focus: [f64; 3],
    zoom: f64,
    cut: u32,
    timepoint: u32,
    layers: Vec<LayerChannelSummary>,
    windows: HashMap<(u64, usize), [f64; 2]>,
}

impl DatasetResourcePool {
    fn bind(&mut self, descriptor: DatasetImageDescriptor) -> DatasetResourceKey {
        self.clock = self.clock.wrapping_add(1);
        let key = DatasetResourceKey {
            dataset_id: descriptor.dataset_id.clone(),
            source_revision: descriptor.source_revision.clone(),
        };
        self.current_by_dataset
            .insert(descriptor.dataset_id.clone(), key.clone());
        self.resources
            .entry(key.clone())
            .and_modify(|resource| {
                resource.descriptor = descriptor.clone();
                resource.last_used = self.clock;
            })
            .or_insert(DatasetResource {
                descriptor,
                loaded_tiles: HashMap::new(),
                last_used: self.clock,
            });
        while self.resources.len() > 12 {
            let Some(evict) = self
                .resources
                .iter()
                .filter(|(candidate, _)| *candidate != &key)
                .min_by_key(|(_, resource)| resource.last_used)
                .map(|(candidate, _)| candidate.clone())
            else {
                break;
            };
            self.resources.remove(&evict);
            self.current_by_dataset
                .retain(|_, current| current != &evict);
        }
        key
    }

    fn descriptor(&mut self, dataset: &str) -> Option<DatasetImageDescriptor> {
        let key = self.current_by_dataset.get(dataset)?.clone();
        self.clock = self.clock.wrapping_add(1);
        let resource = self.resources.get_mut(&key)?;
        resource.last_used = self.clock;
        Some(resource.descriptor.clone())
    }

    fn tile_loaded(&self, key: &DatasetResourceKey, url: &str) -> bool {
        self.resources
            .get(key)
            .is_some_and(|resource| resource.loaded_tiles.contains_key(url))
    }

    fn mark_tile_loaded(&mut self, key: &DatasetResourceKey, url: String) {
        self.clock = self.clock.wrapping_add(1);
        if let Some(resource) = self.resources.get_mut(key) {
            resource.last_used = self.clock;
            resource.loaded_tiles.insert(url, self.clock);
            if resource.loaded_tiles.len() > 8_192 {
                if let Some(oldest) = resource
                    .loaded_tiles
                    .iter()
                    .min_by_key(|(_, used)| **used)
                    .map(|(url, _)| url.clone())
                {
                    resource.loaded_tiles.remove(&oldest);
                }
            }
        }
    }
}

/// UI name retained while the implementation migrates to the shared protocol vocabulary.
pub type Plane = OrthogonalPlane;

/// Two-dimensional label sources have no Z samples and therefore expose only their XY plane.
fn label_supports_plane(shape_xyz: [u32; 3], plane: Plane) -> bool {
    shape_xyz[2] > 1 || plane == Plane::Xy
}

/// Tables without measured Z positions can be cut along X or Y, but an XY slab would invent Z.
fn object_supports_cut(has_z: bool, plane: Plane) -> bool {
    has_z || plane.axes().2 != Axis3::Z.index()
}

struct Socket {
    ws: web_sys::WebSocket,
    open: bool,
    queued: Vec<String>,
    _closures: Vec<Closure<dyn FnMut(JsValue)>>,
}

fn saved_analysis_split_ratio() -> f64 {
    window()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|storage| storage.get_item("rozt.analysisSplitRatio").ok().flatten())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0.5_f64)
        .clamp(0.2, 0.8)
}

fn saved_grid_split_ratio() -> [f64; 2] {
    let storage = window().local_storage().ok().flatten();
    ["rozt.gridSplitX", "rozt.gridSplitY"].map(|key| {
        storage
            .as_ref()
            .and_then(|storage| storage.get_item(key).ok().flatten())
            .and_then(|value| value.parse().ok())
            .unwrap_or(0.5_f64)
            .clamp(0.2, 0.8)
    })
}

fn analysis_workspace_cache_key(collection_id: &str) -> String {
    format!("rozt.analysisWorkspace.v{ANALYSIS_WORKSPACE_CACHE_VERSION}.{collection_id}")
}

fn load_analysis_workspace_cache(collection_id: &str) -> Option<AnalysisWorkspaceCache> {
    let value = window()
        .local_storage()
        .ok()
        .flatten()?
        .get_item(&analysis_workspace_cache_key(collection_id))
        .ok()
        .flatten()?;
    serde_json::from_str::<AnalysisWorkspaceCache>(&value)
        .ok()
        .filter(|cache| {
            cache.version == ANALYSIS_WORKSPACE_CACHE_VERSION
                && cache.collection_id == collection_id
        })
}

/// A pyramid build submitted from the viewer, as its "Build pyramid" action shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct PyramidJobView {
    pub id: String,
    pub dataset: String,
    pub state: JobLifecycleState,
    pub percent: Option<f64>,
    pub message: String,
}

pub const BUILD_PYRAMID_DEFINITION: &str = "dataset.build-pyramid";

/// The expensive, dataset-specific part of an inactive workspace tab. Durable bookmarks and
/// tab switching deliberately share [`ViewerSnapshot`] for semantic state; this private cache
/// also retains already rendered pixels and decoded browser chunks for an immediate repaint.
struct DatasetTabCache {
    viewer: ViewerSnapshot,
    renderer: Renderer,
    slices: Option<Slices>,
    volume_png: Option<String>,
    voxel_shape: Option<[u32; 3]>,
    voxel_spacing: [f64; 3],
    spatial_units: [Option<String>; 3],
    pyramid_shapes_xyz: Vec<[u32; 3]>,
    layers: Vec<LayerChannelSummary>,
    annotation_layers: Vec<AnnotationLayer>,
    annotation_layer: Option<u64>,
    annotation_styles: HashMap<u64, AnnotationViewStyle>,
    annotation_tool: AnnotationTool,
    label_layers: Vec<LabelUiState>,
    object_layers: Vec<ObjectUiState>,
    measurement_tables: Vec<MeasurementUiState>,
    segmentations: Vec<SegmentationSummary>,
    tracking: Vec<TrackingSummary>,
    chunk_cache: Option<newvolim_residency::ChunkCache>,
}

fn default_sam_label_schema() -> AnnotationClassSchema {
    AnnotationClassSchema {
        schema_id: "rozt-annotation-types".into(),
        revision_id: "initial".into(),
        name: "Annotation types".into(),
        classes: vec![AnnotationClassDefinition {
            class_id: 1,
            name: "Object".into(),
            color_rgba: [55, 196, 255, 255],
            parent_class_id: None,
            description: None,
            ontology_term: None,
            disabled: false,
        }],
    }
}

/// Everything the page knows, as signals; `Copy` so every component and closure can hold it.
#[derive(Clone, Copy)]
pub struct Session {
    pub origin: RwSignal<String>,
    pub origin_entry: RwSignal<String>,
    pub datasets: RwSignal<Vec<String>>,
    pub collections: RwSignal<Vec<CollectionSummary>>,
    pub selected_collection: RwSignal<Option<CollectionManifest>>,
    pub analysis_embedding: RwSignal<Option<Arc<EmbeddingSample>>>,
    pub analysis_embedding_loading: RwSignal<bool>,
    pub analysis_embedding_axes: RwSignal<Vec<String>>,
    pub analysis_embedding_3d: RwSignal<bool>,
    pub analysis_embedding_camera: RwSignal<[f64; 3]>,
    pub analysis_scree_open: RwSignal<bool>,
    pub analysis_selected_object: RwSignal<Option<EmbeddingPoint>>,
    pub analysis_located_object: RwSignal<Option<LocatedObject>>,
    pub analysis_selected_objects: RwSignal<Vec<EmbeddingPoint>>,
    pub analysis_predicates: RwSignal<Vec<CollectionRangePredicate>>,
    pub analysis_histogram: RwSignal<Option<CollectionHistogram>>,
    pub analysis_grouped_histogram: RwSignal<Option<CollectionHistogram>>,
    pub analysis_grouped_histogram_loading: RwSignal<bool>,
    /// The user's "Split histograms by color" choice. It survives measure and color changes; the
    /// split is only drawn while the color column has a few categories.
    pub analysis_split_histograms: RwSignal<bool>,
    pub analysis_histogram_column: RwSignal<Option<String>>,
    pub analysis_color_column: RwSignal<Option<String>>,
    analysis_pending_selection: StoredValue<Vec<ObjectRef>>,
    pub dataset_entries: RwSignal<Vec<DatasetListEntry>>,
    pub dataset: RwSignal<Option<String>>,
    pub open_datasets: RwSignal<Vec<String>>,
    tab_cache: StoredValue<HashMap<String, DatasetTabCache>>,
    /// Dataset, semantic state, and the number of metadata refreshes which must settle before
    /// that state is reapplied. This prevents whichever response finishes last from resetting a
    /// restored tab.
    pending_tab_snapshot: StoredValue<Option<(String, ViewerSnapshot, u8)>>,
    pub workspace_page: RwSignal<WorkspacePage>,
    pub auth_session: RwSignal<Option<AuthSession>>,
    pub auth_checked: RwSignal<bool>,
    pub jobs: RwSignal<Vec<JobSummary>>,
    pub movies: RwSignal<Vec<MovieProjectSummary>>,
    pub bookmarks: RwSignal<Vec<BookmarkSummary>>,
    pub shared_views: RwSignal<Vec<SharedViewSummary>>,
    pub active_bookmark: RwSignal<Option<Bookmark>>,
    pending_shared_view: StoredValue<Option<SharedView>>,
    pub movie: RwSignal<Option<MovieProject>>,
    pub movie_time: RwSignal<f64>,
    pub movie_playing: RwSignal<bool>,
    pub movie_frame_scene: RwSignal<Option<SceneSnapshot>>,
    movie_preview_generation: StoredValue<u64>,
    pub job_definitions: RwSignal<Vec<JobDefinitionSummary>>,
    pub job_output_roots: RwSignal<Vec<JobOutputRootSummary>>,
    pub selected_job: RwSignal<Option<JobDetail>>,
    pub selected_job_progress: RwSignal<Option<JobRunProgress>>,
    pub selected_job_events: RwSignal<Vec<serde_json::Value>>,
    pub selected_job_stdout: RwSignal<String>,
    pub selected_job_stderr: RwSignal<String>,
    pub job_label_preview: RwSignal<Option<JobLabelPreviewSummary>>,
    /// The `dataset.build-pyramid` job this page submitted, followed until it ends; on success
    /// the dataset it changed is reopened so the new levels are used.
    pub pyramid_job: RwSignal<Option<PyramidJobView>>,
    job_outputs_seen: StoredValue<HashSet<String>>,
    jobs_refresh_inflight: StoredValue<bool>,
    jobs_socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    jobs_socket_generation: StoredValue<u64>,
    pub layers: RwSignal<Vec<LayerChannelSummary>>,
    pub source_revision: RwSignal<String>,
    image_resources: StoredValue<DatasetResourcePool>,
    next_pane_id: StoredValue<u8>,
    pending_image_view: StoredValue<Option<PendingImageView>>,
    pub annotation_layers: RwSignal<Vec<AnnotationLayer>>,
    pub annotation_loading: RwSignal<bool>,
    pub annotation_loading_count: RwSignal<Option<usize>>,
    pub feature_loading: RwSignal<bool>,
    pub label_layers: RwSignal<Vec<LabelUiState>>,
    pub hovered_labels: RwSignal<Vec<(String, LabelInspection)>>,
    pub hovered_label_position: RwSignal<Option<(Plane, [u32; 3])>>,
    pub object_layers: RwSignal<Vec<ObjectUiState>>,
    pub object_drawn_counts: RwSignal<[HashMap<String, usize>; 3]>,
    pub measurement_tables: RwSignal<Vec<MeasurementUiState>>,
    pub segmentations: RwSignal<Vec<SegmentationSummary>>,
    pub segmentation_trash: RwSignal<Vec<TrashEntry>>,
    pub region_counts: RwSignal<Vec<RegionCount>>,
    pub feature_generation: RwSignal<u64>,
    object_query_generations: StoredValue<HashMap<String, u64>>,
    /// Last query bounds of the XY, XZ, and YZ panes, for reloading after a review edit.
    last_plane_object_bounds: StoredValue<PerPlane<Option<[f64; 6]>>>,
    /// The 3D overlay request last sent with a volume frame, so a 2D pan does not re-render 3D.
    last_overlay_key: StoredValue<String>,
    /// The browser path's 3D marker set, by the URL it was fetched from.
    object_marker_cache: StoredValue<
        Option<(
            String,
            std::sync::Arc<newvolim_residency::points::MarkerSet>,
        )>,
    >,
    /// 3D detection markers drawn and objects matched, for "showing N of M".
    pub object_marker_stats: RwSignal<Option<(u64, u64)>>,
    label_hover_generation: StoredValue<u64>,
    pub annotation_roi_tables: RwSignal<Vec<RoiTableSummary>>,
    pub annotation_layer: RwSignal<Option<u64>>,
    pub annotation_tool: RwSignal<AnnotationTool>,
    /// Held while Space temporarily turns a left-button drag into navigation without changing
    /// the selected annotation or SAM tool.
    pub temporary_pan: RwSignal<bool>,
    pub annotation_class: RwSignal<String>,
    pub annotation_class_color: RwSignal<[u8; 3]>,
    pub annotation_object_type: RwSignal<ObjectType>,
    pub annotation_stroke_width: RwSignal<Option<f64>>,
    pub annotation_dense_region: RwSignal<bool>,
    pub annotation_filter: RwSignal<Option<String>>,
    pub annotation_world_radius: RwSignal<bool>,
    pub annotation_radius: RwSignal<f64>,
    pub annotation_class_radii: RwSignal<HashMap<String, f64>>,
    pub selected_annotation: RwSignal<Option<u64>>,
    pub annotation_filled: RwSignal<bool>,
    pub annotation_color_by_class: RwSignal<bool>,
    pub annotation_opacity: RwSignal<f64>,
    pub annotation_point_size: RwSignal<f64>,
    pub annotation_slab: RwSignal<f64>,
    pub annotation_draft: RwSignal<Vec<[f64; 2]>>,
    pub annotation_draft_plane: RwSignal<Plane>,
    pub segmentation_models: RwSignal<Vec<SegmentationModelRevision>>,
    pub annotation_snapshots: RwSignal<Vec<AnnotationSnapshotSummary>>,
    pub sam_model_revision_id: RwSignal<Option<String>>,
    pub sam_label_schema: RwSignal<AnnotationClassSchema>,
    pub sam_active_class_id: RwSignal<u32>,
    pub sam_work_areas: RwSignal<Vec<SamWorkArea>>,
    pub sam_work_area: RwSignal<Option<SamWorkArea>>,
    /// Invalidates list responses that began before a newer refresh or local mutation.
    sam_work_areas_generation: StoredValue<u64>,
    pub sam_area_save_inflight: RwSignal<bool>,
    pub sam_area_save_dirty: RwSignal<bool>,
    /// A Preview click made while prompt persistence is still in flight. Run it as soon as the
    /// last queued save completes instead of making the user click Preview a second time.
    sam_preview_after_save: StoredValue<bool>,
    pub sam_prompts: RwSignal<SamPromptSet>,
    pub sam_prompt_undo: RwSignal<Vec<SamPromptSet>>,
    pub sam_prompt_redo: RwSignal<Vec<SamPromptSet>>,
    /// Direct include/exclude/reset edits composed over the current model proposal.
    pub sam_corrections: RwSignal<Vec<SamMaskStroke>>,
    /// Redo stack for direct mask corrections; each stroke is one drag/undo step.
    pub sam_correction_redo: RwSignal<Vec<SamMaskStroke>>,
    pub sam_mask_session: RwSignal<Option<SamMaskSessionState>>,
    sam_mask_tiles: StoredValue<HashMap<(u32, u32), SamMaskTilePlanes>>,
    /// User-facing SAM brush diameter in CSS pixels. Strokes convert this to level-zero pixels
    /// when they are committed, so an existing correction does not change when the view zooms.
    pub sam_brush_diameter: RwSignal<f64>,
    pub sam_result_name: RwSignal<String>,
    pub sam_accept_mode: RwSignal<SamAcceptMode>,
    pub sam_label_id: RwSignal<u64>,
    pub sam_preview: RwSignal<Option<SamPreviewResponse>>,
    pub sam_candidate: RwSignal<u32>,
    pub sam_inference: RwSignal<bool>,
    pub sam_propagation: RwSignal<Option<SamPropagationStatus>>,
    pub sam_propagation_preview_z: RwSignal<Option<u32>>,
    pub sam_propagation_masks: RwSignal<Vec<(u64, u32, SamRleMask)>>,
    pub sam_z_start: RwSignal<u32>,
    pub sam_z_end: RwSignal<u32>,
    pub sam_direction: RwSignal<SamPropagationDirection>,
    sam_propagation_generation: StoredValue<u64>,
    pub line_profile: RwSignal<Option<LineProfileView>>,
    pub gate_editor: RwSignal<Option<GateEditorState>>,
    pub gate_polygon_draft: RwSignal<Vec<[f64; 2]>>,
    pub object_context_menu: RwSignal<Option<ObjectContextMenu>>,
    /// The Proofread tab's tool, seeds and selection.
    pub proofread: RwSignal<ProofreadState>,
    pub sam_area_context_menu: RwSignal<Option<SamAreaContextMenu>>,
    pub review_undo_toast: RwSignal<Option<(String, u64)>>,
    gate_generation: StoredValue<u64>,
    gate_abort: StoredValue<Option<web_sys::AbortController>>,
    pub profile_normalize: RwSignal<bool>,
    profile_generation: StoredValue<u64>,
    annotation_create_inflight: StoredValue<bool>,
    queued_annotations: StoredValue<Vec<Annotation>>,
    annotation_undo: StoredValue<Vec<(u64, Vec<Annotation>)>>,
    annotation_styles: StoredValue<HashMap<u64, AnnotationViewStyle>>,
    pub voxel_shape: RwSignal<Option<[u32; 3]>>,
    pub voxel_spacing: RwSignal<[f64; 3]>,
    pub spatial_units: RwSignal<[Option<String>; 3]>,
    pub timepoint: RwSignal<u32>,
    pub timepoint_count: RwSignal<u32>,
    /// Tracking results of the open dataset, by detections table.
    pub tracking: RwSignal<Vec<TrackingSummary>>,
    /// The selected track, followed across timepoints.
    pub selected_track: RwSignal<Option<TrackSelection>>,
    /// The lineage around the selected track, for the lineage pane.
    pub track_lineage: RwSignal<Option<LineageResponse>>,
    /// Branching lineages of the field, for the lineage pane's overview.
    pub lineage_overview: RwSignal<Vec<LineageComponent>>,
    pub trail_settings: RwSignal<TrailSettings>,
    /// Trails of each slice pane (XY, XZ, YZ), for the current timepoint and viewport.
    pub trails: RwSignal<PerPlane<PaneTrails>>,
    pub series: RwSignal<SeriesState>,
    /// Cheap HCS plate catalog rows. Per-well metadata is loaded only for `selected_plate`.
    pub plates: RwSignal<Vec<PlateListEntry>>,
    pub selected_plate: RwSignal<Option<PlateDetail>>,
    pub selected_plate_well: RwSignal<Option<(String, String)>>,
    pub plate_loading: RwSignal<bool>,
    pub plate_error: RwSignal<Option<String>>,
    pub plate_display: RwSignal<PlateDisplayMode>,
    trail_generation: StoredValue<PerPlane<u64>>,
    /// The voxel at the centre of every slice pane: the integer crosshair the slices are cut
    /// at, derived from `focus`.
    pub crosshair: RwSignal<[u32; 3]>,
    /// The point at the centre of the slice panes, in voxels, continuous so a pan is smooth;
    /// `crosshair` is its floor.
    pub focus: RwSignal<[f64; 3]>,
    /// Zoom of the XY, XZ and YZ panes over their slice: 1 fits the whole slice.
    pub zoom_2d: RwSignal<PerPlane<f64>>,
    pub pyramid_shapes_xyz: RwSignal<Vec<[u32; 3]>>,
    /// The authoritative black/white LUT shared by slice and volume rendering.
    pub slice_windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    /// Selected channels omitted only from 3D. Absence means the default: include in 3D.
    pub volume_channel_exclusions: RwSignal<HashSet<(u64, usize)>>,
    pub tile_generation: RwSignal<u64>,
    /// False until the first dataset response has selected its final 2D or 3D layout and the
    /// browser has had a frame to apply it.
    pub dataset_layout_ready: RwSignal<bool>,
    /// Explicit navigation lifecycle. Dataset metadata may provide a shape before any view has
    /// chosen a focus, so shape availability cannot stand in for initialized navigation.
    navigation_seeded: StoredValue<bool>,
    /// Bumped on window resize so pane geometry recomputes.
    pub layout_tick: RwSignal<u32>,
    pub camera: RwSignal<Camera>,
    pub view_mode: RwSignal<ViewMode>,
    pub pane_preset: RwSignal<PanePreset>,
    previous_preset: StoredValue<Option<PanePreset>>,
    pub analysis_split_ratio: RwSignal<f64>,
    pub grid_split_ratio: RwSignal<[f64; 2]>,
    /// Keep linked orthogonal panes spatially stable while wheel zooming. Enabled by default.
    pub centered_2d_zoom: RwSignal<bool>,
    /// Whether image intensity volumes participate in 3D rendering. Overlays remain visible.
    pub image_volume_visible: RwSignal<bool>,
    pub renderer: RwSignal<Renderer>,
    pub slices: RwSignal<Option<Slices>>,
    pub volume_png: RwSignal<Option<String>>,
    pub status: RwSignal<String>,
    pub error: RwSignal<Option<String>>,
    /// A sticky note in the status line (why the renderer fell back), cleared on the next
    /// renderer or view change.
    pub notice: RwSignal<Option<String>>,
    /// Why no renderer can draw this dataset in 3D (its chunks exceed a GPU page at every
    /// level), shown in the volume pane instead of a frame. No 3D request is sent while set.
    pub volume_unrenderable: RwSignal<Option<String>>,
    pub panel_open: RwSignal<bool>,
    pub busy: RwSignal<bool>,
    socket: StoredValue<Option<Rc<RefCell<Socket>>>, LocalStorage>,
    socket_generation: StoredValue<u64>,
    next_request: StoredValue<u64>,
    volume_inflight: StoredValue<Option<u64>>,
    volume_dirty: StoredValue<bool>,
    volume_preview: StoredValue<bool>,
    volume_preview_generation: StoredValue<u64>,
    ortho_pending: StoredValue<Option<PendingOrthogonalRequest>>,
    ortho_dirty: StoredValue<bool>,
    browser_busy: StoredValue<bool>,
    browser_dirty: StoredValue<bool>,
    channel_inflight: StoredValue<bool>,
    channel_dirty: StoredValue<Option<ChannelEdit>>,
    channel_tile_dirty: StoredValue<bool>,
    /// Scene-wide see-through depth (the server's `depthScale`), shown at once and sent
    /// latest-only.
    pub depth_scale: RwSignal<f32>,
    settings_inflight: StoredValue<bool>,
    settings_dirty: StoredValue<Option<SceneSettings>>,
    /// The browser renderer's chunk cache, kept across frames (taken during a frame).
    chunk_cache: StoredValue<Option<newvolim_residency::ChunkCache>>,
    volume_canvas: NodeRef<leptos::html::Canvas>,
    volume_pane: NodeRef<leptos::html::Div>,
    /// The XY, XZ and YZ panes; the first visible one sizes the orthogonal request.
    ortho_panes: PerPlane<NodeRef<leptos::html::Div>>,
}

impl Session {
    fn allocate_pane_id(self) -> PaneId {
        let id = self.next_pane_id.get_value();
        self.next_pane_id.set_value(id.wrapping_add(1));
        PaneId(id)
    }

    fn cached_image_descriptor(self, dataset: &str) -> Option<DatasetImageDescriptor> {
        self.image_resources
            .try_update_value(|pool| pool.descriptor(dataset))
            .flatten()
    }

    fn cache_image_descriptor(self, descriptor: DatasetImageDescriptor) -> DatasetResourceKey {
        self.image_resources
            .try_update_value(|pool| pool.bind(descriptor))
            .expect("image resource pool is live")
    }

    fn image_tile_loaded(self, dataset: &str, revision: &str, url: &str) -> bool {
        let key = DatasetResourceKey {
            dataset_id: dataset.to_owned(),
            source_revision: revision.to_owned(),
        };
        self.image_resources
            .with_value(|pool| pool.tile_loaded(&key, url))
    }

    fn open_from_image_view(self, view: PendingImageView) {
        let dataset = view.dataset.clone();
        self.pending_image_view.set_value(Some(view));
        self.open(dataset);
    }

    fn apply_pending_image_view(self, dataset: &str) {
        let Some(view) = self.pending_image_view.get_value() else {
            return;
        };
        if view.dataset != dataset {
            return;
        }
        self.pending_image_view.set_value(None);
        let mut focus = view.focus;
        focus[2] = f64::from(view.cut);
        self.focus.set(focus);
        self.crosshair
            .set(focus.map(|value| value.max(0.0).floor() as u32));
        self.zoom_2d
            .update(|zooms| *zooms.get_mut(Plane::Xy) = view.zoom);
        self.timepoint.set(view.timepoint);
        self.layers.set(view.layers);
        self.slice_windows.set(view.windows);
        self.navigation_seeded.set_value(true);
        self.tile_generation
            .update(|value| *value = value.wrapping_add(1));
    }

    fn sam_tool_supported(self, tool: AnnotationTool) -> bool {
        let required = match tool {
            AnnotationTool::SamPositive => SegmentationPromptCapability::PositivePoints,
            AnnotationTool::SamNegative => SegmentationPromptCapability::NegativePoints,
            AnnotationTool::SamBox => SegmentationPromptCapability::Boxes,
            AnnotationTool::SamPolygon
            | AnnotationTool::SamBrushAdd
            | AnnotationTool::SamBrushSubtract
            | AnnotationTool::SamBrushErase => SegmentationPromptCapability::DenseMask,
            _ => return true,
        };
        let selected = self.sam_model_revision_id.get();
        self.segmentation_models.get().into_iter().any(|model| {
            Some(&model.revision_id) == selected.as_ref() && model.prompts.contains(&required)
        })
    }

    fn uses_plane_tile_cache(self) -> bool {
        self.voxel_shape.get_untracked().is_some()
            && !self.pyramid_shapes_xyz.get_untracked().is_empty()
    }

    fn selected_sam_model_supports(self, plane: Plane) -> bool {
        let selected = self.sam_model_revision_id.get_untracked();
        self.segmentation_models
            .get_untracked()
            .into_iter()
            .find(|model| Some(model.revision_id.as_str()) == selected.as_deref())
            .is_none_or(|model| model.interactive_planes.contains(&plane))
    }

    fn new() -> Self {
        Self {
            origin: RwSignal::new(String::new()),
            origin_entry: RwSignal::new(String::new()),
            datasets: RwSignal::new(Vec::new()),
            collections: RwSignal::new(Vec::new()),
            selected_collection: RwSignal::new(None),
            analysis_embedding: RwSignal::new(None),
            analysis_embedding_loading: RwSignal::new(false),
            analysis_embedding_axes: RwSignal::new(Vec::new()),
            analysis_embedding_3d: RwSignal::new(false),
            analysis_embedding_camera: RwSignal::new([0.65, -0.45, 1.0]),
            analysis_scree_open: RwSignal::new(false),
            analysis_selected_object: RwSignal::new(None),
            analysis_located_object: RwSignal::new(None),
            analysis_selected_objects: RwSignal::new(Vec::new()),
            analysis_predicates: RwSignal::new(Vec::new()),
            analysis_histogram: RwSignal::new(None),
            analysis_grouped_histogram: RwSignal::new(None),
            analysis_grouped_histogram_loading: RwSignal::new(false),
            analysis_split_histograms: RwSignal::new(false),
            analysis_histogram_column: RwSignal::new(None),
            analysis_color_column: RwSignal::new(None),
            analysis_pending_selection: StoredValue::new(Vec::new()),
            dataset_entries: RwSignal::new(Vec::new()),
            dataset: RwSignal::new(None),
            open_datasets: RwSignal::new(Vec::new()),
            tab_cache: StoredValue::new(HashMap::new()),
            pending_tab_snapshot: StoredValue::new(None),
            workspace_page: RwSignal::new(WorkspacePage::Datasets),
            auth_session: RwSignal::new(None),
            auth_checked: RwSignal::new(false),
            jobs: RwSignal::new(Vec::new()),
            movies: RwSignal::new(Vec::new()),
            bookmarks: RwSignal::new(Vec::new()),
            shared_views: RwSignal::new(Vec::new()),
            active_bookmark: RwSignal::new(None),
            pending_shared_view: StoredValue::new(None),
            movie: RwSignal::new(None),
            movie_time: RwSignal::new(0.0),
            movie_playing: RwSignal::new(false),
            movie_frame_scene: RwSignal::new(None),
            movie_preview_generation: StoredValue::new(0),
            job_definitions: RwSignal::new(Vec::new()),
            job_output_roots: RwSignal::new(Vec::new()),
            selected_job: RwSignal::new(None),
            selected_job_progress: RwSignal::new(None),
            selected_job_events: RwSignal::new(Vec::new()),
            selected_job_stdout: RwSignal::new(String::new()),
            selected_job_stderr: RwSignal::new(String::new()),
            job_label_preview: RwSignal::new(None),
            pyramid_job: RwSignal::new(None),
            job_outputs_seen: StoredValue::new(HashSet::new()),
            jobs_refresh_inflight: StoredValue::new(false),
            jobs_socket: StoredValue::new_local(None),
            jobs_socket_generation: StoredValue::new(0),
            layers: RwSignal::new(Vec::new()),
            source_revision: RwSignal::new(String::new()),
            image_resources: StoredValue::new(DatasetResourcePool::default()),
            next_pane_id: StoredValue::new(128),
            pending_image_view: StoredValue::new(None),
            annotation_layers: RwSignal::new(Vec::new()),
            annotation_loading: RwSignal::new(false),
            annotation_loading_count: RwSignal::new(None),
            feature_loading: RwSignal::new(false),
            label_layers: RwSignal::new(Vec::new()),
            hovered_labels: RwSignal::new(Vec::new()),
            hovered_label_position: RwSignal::new(None),
            object_layers: RwSignal::new(Vec::new()),
            object_drawn_counts: RwSignal::new(std::array::from_fn(|_| HashMap::new())),
            measurement_tables: RwSignal::new(Vec::new()),
            segmentations: RwSignal::new(Vec::new()),
            segmentation_trash: RwSignal::new(Vec::new()),
            region_counts: RwSignal::new(Vec::new()),
            feature_generation: RwSignal::new(0),
            object_query_generations: StoredValue::new(HashMap::new()),
            last_plane_object_bounds: StoredValue::new(PerPlane::from_fn(|_| None)),
            last_overlay_key: StoredValue::new(String::new()),
            object_marker_cache: StoredValue::new(None),
            object_marker_stats: RwSignal::new(None),
            label_hover_generation: StoredValue::new(0),
            annotation_roi_tables: RwSignal::new(Vec::new()),
            annotation_layer: RwSignal::new(None),
            annotation_tool: RwSignal::new(AnnotationTool::Pan),
            temporary_pan: RwSignal::new(false),
            annotation_class: RwSignal::new(String::new()),
            annotation_class_color: RwSignal::new([51, 230, 255]),
            annotation_object_type: RwSignal::new(ObjectType::Annotation),
            annotation_stroke_width: RwSignal::new(None),
            annotation_dense_region: RwSignal::new(false),
            annotation_filter: RwSignal::new(None),
            annotation_world_radius: RwSignal::new(false),
            annotation_radius: RwSignal::new(20.0),
            annotation_class_radii: RwSignal::new(HashMap::new()),
            selected_annotation: RwSignal::new(None),
            annotation_filled: RwSignal::new(false),
            annotation_color_by_class: RwSignal::new(false),
            annotation_opacity: RwSignal::new(0.95),
            annotation_point_size: RwSignal::new(11.0),
            annotation_slab: RwSignal::new(8.0),
            annotation_draft: RwSignal::new(Vec::new()),
            annotation_draft_plane: RwSignal::new(Plane::Xy),
            segmentation_models: RwSignal::new(Vec::new()),
            annotation_snapshots: RwSignal::new(Vec::new()),
            sam_model_revision_id: RwSignal::new(None),
            sam_label_schema: RwSignal::new(default_sam_label_schema()),
            sam_active_class_id: RwSignal::new(1),
            sam_work_areas: RwSignal::new(Vec::new()),
            sam_work_area: RwSignal::new(None),
            sam_work_areas_generation: StoredValue::new(0),
            sam_area_save_inflight: RwSignal::new(false),
            sam_area_save_dirty: RwSignal::new(false),
            sam_preview_after_save: StoredValue::new(false),
            sam_prompts: RwSignal::new(SamPromptSet {
                revision: 0,
                z: 0,
                points: Vec::new(),
                boxes: Vec::new(),
                mask_strokes: Vec::new(),
                mask_session: None,
            }),
            sam_prompt_undo: RwSignal::new(Vec::new()),
            sam_prompt_redo: RwSignal::new(Vec::new()),
            sam_corrections: RwSignal::new(Vec::new()),
            sam_correction_redo: RwSignal::new(Vec::new()),
            sam_mask_session: RwSignal::new(None),
            sam_mask_tiles: StoredValue::new(HashMap::new()),
            sam_brush_diameter: RwSignal::new(24.0),
            sam_result_name: RwSignal::new("sam-result".into()),
            sam_accept_mode: RwSignal::new(SamAcceptMode::NewResult),
            sam_label_id: RwSignal::new(1),
            sam_preview: RwSignal::new(None),
            sam_candidate: RwSignal::new(0),
            sam_inference: RwSignal::new(false),
            sam_propagation: RwSignal::new(None),
            sam_propagation_preview_z: RwSignal::new(None),
            sam_propagation_masks: RwSignal::new(Vec::new()),
            sam_z_start: RwSignal::new(0),
            sam_z_end: RwSignal::new(0),
            sam_direction: RwSignal::new(SamPropagationDirection::Both),
            sam_propagation_generation: StoredValue::new(0),
            line_profile: RwSignal::new(None),
            gate_editor: RwSignal::new(None),
            gate_polygon_draft: RwSignal::new(Vec::new()),
            object_context_menu: RwSignal::new(None),
            proofread: RwSignal::new(ProofreadState::default()),
            sam_area_context_menu: RwSignal::new(None),
            review_undo_toast: RwSignal::new(None),
            gate_generation: StoredValue::new(0),
            gate_abort: StoredValue::new(None),
            profile_normalize: RwSignal::new(false),
            profile_generation: StoredValue::new(0),
            annotation_create_inflight: StoredValue::new(false),
            queued_annotations: StoredValue::new(Vec::new()),
            annotation_undo: StoredValue::new(Vec::new()),
            annotation_styles: StoredValue::new(HashMap::new()),
            voxel_shape: RwSignal::new(None),
            voxel_spacing: RwSignal::new([1.0; 3]),
            spatial_units: RwSignal::new([None, None, None]),
            timepoint: RwSignal::new(0),
            timepoint_count: RwSignal::new(1),
            tracking: RwSignal::new(Vec::new()),
            selected_track: RwSignal::new(None),
            track_lineage: RwSignal::new(None),
            lineage_overview: RwSignal::new(Vec::new()),
            trail_settings: RwSignal::new(TrailSettings::default()),
            trails: RwSignal::new(PerPlane::from_fn(|_| PaneTrails::default())),
            series: RwSignal::new(SeriesState::default()),
            plates: RwSignal::new(Vec::new()),
            selected_plate: RwSignal::new(None),
            selected_plate_well: RwSignal::new(None),
            plate_loading: RwSignal::new(false),
            plate_error: RwSignal::new(None),
            plate_display: RwSignal::new(PlateDisplayMode::None),
            trail_generation: StoredValue::new(PerPlane::from_fn(|_| 0)),
            crosshair: RwSignal::new([0; 3]),
            focus: RwSignal::new([0.0; 3]),
            zoom_2d: RwSignal::new(PerPlane::from_fn(|_| 1.0)),
            pyramid_shapes_xyz: RwSignal::new(Vec::new()),
            slice_windows: RwSignal::new(HashMap::new()),
            volume_channel_exclusions: RwSignal::new(HashSet::new()),
            tile_generation: RwSignal::new(js_sys::Date::now() as u64),
            dataset_layout_ready: RwSignal::new(false),
            navigation_seeded: StoredValue::new(false),
            layout_tick: RwSignal::new(0),
            camera: RwSignal::new(Camera::default()),
            view_mode: RwSignal::new(ViewMode::Grid),
            pane_preset: RwSignal::new(PanePreset::VolumeReview),
            previous_preset: StoredValue::new(None),
            analysis_split_ratio: RwSignal::new(saved_analysis_split_ratio()),
            grid_split_ratio: RwSignal::new(saved_grid_split_ratio()),
            centered_2d_zoom: RwSignal::new(true),
            image_volume_visible: RwSignal::new(true),
            renderer: RwSignal::new(Renderer::Server),
            slices: RwSignal::new(None),
            volume_png: RwSignal::new(None),
            status: RwSignal::new("Not connected".into()),
            error: RwSignal::new(None),
            notice: RwSignal::new(None),
            volume_unrenderable: RwSignal::new(None),
            panel_open: RwSignal::new(true),
            busy: RwSignal::new(false),
            socket: StoredValue::new_local(None),
            socket_generation: StoredValue::new(0),
            next_request: StoredValue::new(1),
            volume_inflight: StoredValue::new(None),
            volume_dirty: StoredValue::new(false),
            volume_preview: StoredValue::new(false),
            volume_preview_generation: StoredValue::new(0),
            ortho_pending: StoredValue::new(None),
            ortho_dirty: StoredValue::new(false),
            browser_busy: StoredValue::new(false),
            browser_dirty: StoredValue::new(false),
            channel_inflight: StoredValue::new(false),
            channel_dirty: StoredValue::new(None),
            channel_tile_dirty: StoredValue::new(false),
            depth_scale: RwSignal::new(1.0),
            settings_inflight: StoredValue::new(false),
            settings_dirty: StoredValue::new(None),
            chunk_cache: StoredValue::new(None),
            volume_canvas: NodeRef::new(),
            volume_pane: NodeRef::new(),
            ortho_panes: PerPlane::from_fn(|_| NodeRef::new()),
        }
    }

    fn fail(self, message: impl Into<String>) {
        let message = message.into();
        web_sys::console::error_1(&JsValue::from_str(&message));
        self.error.set(Some(message));
    }

    fn update_busy(self) {
        let busy = self.volume_inflight.get_value().is_some()
            || self.ortho_pending.get_value().is_some()
            || self.browser_busy.get_value()
            || self.channel_inflight.get_value()
            || self.settings_inflight.get_value()
            || self.annotation_loading.get_untracked()
            || self.feature_loading.get_untracked();
        self.busy.set(busy);
    }

    /// Resolve the API origin from the entry box (or the page's own origin) and list datasets.
    pub fn connect(self) {
        let location = window().location();
        let protocol = location.protocol().unwrap_or_default();
        let page_origin = location.origin().unwrap_or_default();
        let origin = match api_origin(&protocol, &page_origin, &self.origin_entry.get_untracked()) {
            Ok(origin) => origin,
            Err(message) => return self.fail(message),
        };
        self.origin.set(origin.clone());
        self.error.set(None);
        self.auth_checked.set(false);
        self.status.set(format!("Connecting to {origin}…"));
        spawn_local(async move {
            let auth = match get_json::<AuthSession>(&auth_session_url(&origin)).await {
                Ok(auth) => auth,
                Err(message) => {
                    self.auth_checked.set(true);
                    return self.fail(message);
                }
            };
            self.auth_session.set(Some(auth.clone()));
            self.auth_checked.set(true);
            if auth.required && !auth.authenticated {
                self.status.set("Login required".into());
                return;
            }
            self.open_jobs_socket();
            match get_json::<Vec<SegmentationModelRevision>>(&models_url(&origin)).await {
                Ok(models) => {
                    let selected = self.sam_model_revision_id.get_untracked();
                    if !selected
                        .as_ref()
                        .is_some_and(|id| models.iter().any(|model| &model.revision_id == id))
                    {
                        // The server catalog is sorted for stable presentation, not by runtime
                        // cost. In particular, Base+ sorts before Small and Tiny. Pick the
                        // responsive interactive model deliberately instead of making catalog
                        // ordering an accidental performance policy.
                        let default = models
                            .iter()
                            .find(|model| model.model_id == "sam2.1-hiera-tiny")
                            .or_else(|| models.first())
                            .map(|model| model.revision_id.clone());
                        self.sam_model_revision_id.set(default);
                    }
                    self.segmentation_models.set(models);
                }
                Err(message) => {
                    self.segmentation_models.set(Vec::new());
                    self.sam_model_revision_id.set(None);
                    self.fail(message);
                    return;
                }
            }
            self.status.set(format!("Listing datasets at {origin}…"));
            match get_json::<DatasetList>(&datasets_url(&origin)).await {
                Ok(list) => {
                    self.status
                        .set(format!("{} datasets at {origin}", list.datasets.len()));
                    // A deep link: `?dataset=name` opens that dataset straight away.
                    let wanted =
                        query_parameter("dataset").filter(|name| list.datasets.contains(name));
                    let wanted_page = query_parameter("page");
                    let wanted_job = query_parameter("job");
                    let wanted_plate = query_parameter("plate");
                    let wanted_collection = query_parameter("collection");
                    let wanted_shared_view = query_parameter("sharedView");
                    self.apply_dataset_list(list);
                    if let Some(token) = wanted_shared_view {
                        self.status.set("Opening shared view…".into());
                        match get_json::<SharedView>(&shared_view_url(&origin, &token)).await {
                            Ok(shared)
                                if self.datasets.get_untracked().contains(&shared.dataset_id) =>
                            {
                                let dataset = shared.dataset_id.clone();
                                self.pending_shared_view.set_value(Some(shared));
                                self.open(dataset);
                            }
                            Ok(_) => self
                                .fail("The shared view's dataset is not configured on this server"),
                            Err(message) => self.fail(message),
                        }
                    } else if wanted_page.as_deref() == Some("jobs") {
                        self.show_jobs();
                        if let Some(id) = wanted_job {
                            self.select_job(id);
                        }
                    } else if wanted_page.as_deref() == Some("plates") {
                        self.show_plates();
                        if let Some(id) = wanted_plate {
                            self.open_plate(id);
                        }
                    } else if wanted_page.as_deref() == Some("analysis") {
                        self.show_analysis();
                        if let Some(id) = wanted_collection {
                            self.open_collection(id);
                        }
                    } else if let Some(name) = wanted {
                        if self.dataset.get_untracked().is_none() {
                            self.open(name);
                        }
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn login(self, username: String, password: String) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        self.status.set("Signing in…".into());
        spawn_local(async move {
            let request = LoginRequest { username, password };
            match post_json::<AuthSession, _>(&auth_login_url(&origin), &request).await {
                Ok(auth) => {
                    self.auth_session.set(Some(auth));
                    self.connect();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    /// Sign in as the server's passwordless guest.
    fn login_guest(self) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        self.status.set("Signing in as guest…".into());
        spawn_local(async move {
            match post_json::<AuthSession, _>(&auth_guest_url(&origin), &()).await {
                Ok(auth) => {
                    self.auth_session.set(Some(auth));
                    self.connect();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    /// The signed-in account may view but not change data or run jobs; the server refuses
    /// those operations anyway, this only disables their controls.
    pub(crate) fn readonly(self) -> bool {
        self.auth_session.get().is_some_and(|auth| auth.readonly)
    }

    fn readonly_untracked(self) -> bool {
        self.auth_session
            .get_untracked()
            .is_some_and(|auth| auth.readonly)
    }

    fn logout(self) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match post_json::<AuthSession, _>(&auth_logout_url(&origin), &()).await {
                Ok(auth) => {
                    self.auth_session.set(Some(auth));
                    self.datasets.set(Vec::new());
                    self.collections.set(Vec::new());
                    self.selected_collection.set(None);
                    self.analysis_embedding.set(None);
                    self.analysis_selected_object.set(None);
                    self.dataset_entries.set(Vec::new());
                    self.workspace_page.set(WorkspacePage::Datasets);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn apply_dataset_list(self, list: DatasetList) {
        let plates = list.plates.clone();
        let entries = if list.entries.is_empty() {
            list.datasets
                .iter()
                .map(|name| DatasetListEntry {
                    name: name.clone(),
                    path: vec![name.clone()],
                    overlay_of: None,
                    overlays: Vec::new(),
                })
                .collect()
        } else {
            list.entries
        };
        self.datasets.set(list.datasets);
        self.plates.set(plates);
        self.dataset_entries.set(entries);
    }

    pub fn rescan_datasets(self) {
        let origin = self.origin.get_untracked();
        self.status.set("Rescanning datasets…".into());
        spawn_local(async move {
            match post_json::<DatasetList, _>(&datasets_rescan_url(&origin), &()).await {
                Ok(list) => {
                    let count = list.datasets.len();
                    self.apply_dataset_list(list);
                    if self.dataset.get_untracked().is_some() {
                        self.refresh_features();
                    }
                    self.status.set(format!("Found {count} datasets"));
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn cache_active_tab(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let mut chunk_cache = None;
        self.chunk_cache
            .update_value(|active| chunk_cache = active.take());
        let cached = DatasetTabCache {
            viewer: self.current_viewer_snapshot(),
            renderer: self.renderer.get_untracked(),
            slices: self.slices.get_untracked(),
            volume_png: self.volume_png.get_untracked(),
            voxel_shape: self.voxel_shape.get_untracked(),
            voxel_spacing: self.voxel_spacing.get_untracked(),
            spatial_units: self.spatial_units.get_untracked(),
            pyramid_shapes_xyz: self.pyramid_shapes_xyz.get_untracked(),
            layers: self.layers.get_untracked(),
            annotation_layers: self.annotation_layers.get_untracked(),
            annotation_layer: self.annotation_layer.get_untracked(),
            annotation_styles: self.annotation_styles.get_value(),
            annotation_tool: self.annotation_tool.get_untracked(),
            label_layers: self.label_layers.get_untracked(),
            object_layers: self.object_layers.get_untracked(),
            measurement_tables: self.measurement_tables.get_untracked(),
            segmentations: self.segmentations.get_untracked(),
            tracking: self.tracking.get_untracked(),
            chunk_cache,
        };
        self.tab_cache
            .update_value(|tabs| _ = tabs.insert(dataset, cached));
    }

    /// Restore pixels and metadata synchronously, then return the semantic state which is also
    /// reapplied after fresh metadata arrives. Moving the cache instead of cloning its chunk
    /// words keeps tab switching cheap even with a large WebGPU residency cache.
    fn restore_cached_tab(self, dataset: &str) -> Option<ViewerSnapshot> {
        let mut cached = None;
        self.tab_cache
            .update_value(|tabs| cached = tabs.remove(dataset));
        let cached = cached?;
        let viewer = cached.viewer.clone();
        self.renderer.set(cached.renderer);
        self.slices.set(cached.slices);
        self.volume_png.set(cached.volume_png);
        self.voxel_shape.set(cached.voxel_shape);
        self.voxel_spacing.set(cached.voxel_spacing);
        self.spatial_units.set(cached.spatial_units);
        self.pyramid_shapes_xyz.set(cached.pyramid_shapes_xyz);
        self.layers.set(cached.layers);
        self.annotation_layers.set(cached.annotation_layers);
        self.annotation_styles.set_value(cached.annotation_styles);
        self.select_annotation_layer(cached.annotation_layer);
        self.annotation_tool.set(cached.annotation_tool);
        self.label_layers.set(cached.label_layers);
        self.object_layers.set(cached.object_layers);
        self.measurement_tables.set(cached.measurement_tables);
        self.segmentations.set(cached.segmentations);
        self.tracking.set(cached.tracking);
        self.chunk_cache.set_value(cached.chunk_cache);
        self.dataset_layout_ready
            .set(self.voxel_shape.get_untracked().is_some());
        self.navigation_seeded
            .set_value(self.voxel_shape.get_untracked().is_some());
        Some(viewer)
    }

    pub fn open(self, name: String) {
        if self.dataset.get_untracked().as_ref() == Some(&name) {
            self.workspace_page.set(WorkspacePage::Dataset);
            update_workspace_url(WorkspacePage::Dataset, Some(&name), None);
            return;
        }
        if !self.close_preserving_tab() {
            return;
        }
        self.open_datasets.update(|datasets| {
            if !datasets.contains(&name) {
                datasets.push(name.clone());
            }
        });
        self.workspace_page.set(WorkspacePage::Dataset);
        self.dataset.set(Some(name.clone()));
        update_workspace_url(WorkspacePage::Dataset, Some(&name), None);
        // The first orthogonal response decides whether this dataset has a volume. Starting from
        // Grid makes a later 3D dataset predictable without speculatively rendering one now.
        self.view_mode.set(ViewMode::Grid);
        self.pane_preset.set(PanePreset::VolumeReview);
        self.previous_preset.set_value(None);
        self.error.set(None);
        self.volume_unrenderable.set(None);
        self.status.set(format!("Opening {name}…"));
        let cached = self.restore_cached_tab(&name);
        let had_cached = cached.is_some();
        if let Some(snapshot) = cached.as_ref() {
            self.pending_tab_snapshot
                .set_value(Some((name.clone(), snapshot.clone(), 2)));
        }
        self.refresh_layers();
        self.refresh_movies();
        self.refresh_bookmarks();
        self.refresh_sam_work_areas();
        self.refresh_features();
        self.refresh_annotations();
        if !had_cached {
            self.refresh_settings();
        }
        self.open_socket();
        if let Some(snapshot) = cached {
            self.apply_viewer_snapshot(snapshot);
            self.status.set(format!(
                "Restored cached view for {name}; refreshing metadata…"
            ));
        }
        // The panes mount on the next frame; ask for the first frames at their real sizes. The
        // first orthogonal reply brings the voxel shape and a centred crosshair.
        request_animation_frame(move || {
            self.request_orthogonal();
        });
    }

    pub fn close(self) -> bool {
        self.close_inner(false)
    }

    fn close_preserving_tab(self) -> bool {
        self.close_inner(true)
    }

    fn close_inner(self, preserve_tab: bool) -> bool {
        if !preserve_tab
            && self
                .annotation_layers
                .get_untracked()
                .iter()
                .any(|layer| layer.dirty)
            && !window()
                .confirm_with_message("Unsaved annotations will be lost. Close this dataset?")
                .unwrap_or(false)
        {
            return false;
        }
        if preserve_tab {
            self.cache_active_tab();
        }
        self.pending_tab_snapshot.set_value(None);
        let mask_session = self.sam_mask_session.get_untracked();
        let mask_dataset = self.dataset.get_untracked();
        let mask_origin = self.origin.get_untracked();
        if self.sam_work_area.get_untracked().is_none() {
            if let (Some(session), Some(dataset)) = (mask_session, mask_dataset) {
                spawn_local(async move {
                    let _ =
                        delete_request(&sam_mask_session_url(&mask_origin, &dataset, &session.id))
                            .await;
                });
            }
        }
        self.volume_preview_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.volume_preview.set_value(false);
        self.socket_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        if let Some(socket) = self.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        self.socket.set_value(None);
        self.dataset.set(None);
        self.job_label_preview.set(None);
        self.movies.set(Vec::new());
        self.bookmarks.set(Vec::new());
        self.shared_views.set(Vec::new());
        self.active_bookmark.set(None);
        self.movie.set(None);
        self.movie_time.set(0.0);
        self.movie_playing.set(false);
        self.movie_frame_scene.set(None);
        self.movie_preview_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.layers.set(Vec::new());
        self.select_annotation_layer(None);
        self.annotation_styles.set_value(HashMap::new());
        self.annotation_layers.set(Vec::new());
        self.annotation_loading.set(false);
        self.annotation_loading_count.set(None);
        self.feature_loading.set(false);
        self.label_layers.set(Vec::new());
        self.clear_hovered_labels();
        self.object_layers.set(Vec::new());
        self.object_drawn_counts
            .set(std::array::from_fn(|_| HashMap::new()));
        self.object_query_generations.set_value(HashMap::new());
        self.last_plane_object_bounds
            .set_value(PerPlane::from_fn(|_| None));
        self.last_overlay_key.set_value(String::new());
        self.object_marker_cache.set_value(None);
        self.object_marker_stats.set(None);
        self.measurement_tables.set(Vec::new());
        self.segmentations.set(Vec::new());
        self.segmentation_trash.set(Vec::new());
        self.region_counts.set(Vec::new());
        self.annotation_roi_tables.set(Vec::new());
        self.selected_annotation.set(None);
        self.annotation_tool.set(AnnotationTool::Pan);
        self.annotation_draft.set(Vec::new());
        self.sam_work_areas.set(Vec::new());
        self.sam_work_area.set(None);
        self.sam_work_areas_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.sam_area_save_inflight.set(false);
        self.sam_area_save_dirty.set(false);
        self.sam_preview_after_save.set_value(false);
        self.sam_prompts.set(SamPromptSet {
            revision: 0,
            z: 0,
            points: Vec::new(),
            boxes: Vec::new(),
            mask_strokes: Vec::new(),
            mask_session: None,
        });
        self.sam_prompt_undo.set(Vec::new());
        self.sam_prompt_redo.set(Vec::new());
        self.sam_mask_session.set(None);
        self.sam_mask_tiles.set_value(HashMap::new());
        self.sam_preview.set(None);
        self.sam_candidate.set(0);
        self.sam_inference.set(false);
        self.sam_propagation.set(None);
        self.sam_propagation_preview_z.set(None);
        self.sam_propagation_masks.set(Vec::new());
        self.sam_z_start.set(0);
        self.sam_z_end.set(0);
        self.sam_direction.set(SamPropagationDirection::Both);
        self.sam_propagation_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.line_profile.set(None);
        self.gate_editor.set(None);
        self.gate_polygon_draft.set(Vec::new());
        self.object_context_menu.set(None);
        self.sam_area_context_menu.set(None);
        self.review_undo_toast.set(None);
        self.profile_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.annotation_create_inflight.set_value(false);
        self.queued_annotations.set_value(Vec::new());
        self.annotation_undo.set_value(Vec::new());
        self.voxel_shape.set(None);
        self.source_revision.set(String::new());
        self.voxel_spacing.set([1.0; 3]);
        self.spatial_units.set([None, None, None]);
        self.timepoint.set(0);
        self.timepoint_count.set(1);
        self.pyramid_shapes_xyz.set(Vec::new());
        self.slice_windows.set(HashMap::new());
        self.volume_channel_exclusions.set(HashSet::new());
        self.dataset_layout_ready.set(false);
        self.navigation_seeded.set_value(false);
        self.slices.set(None);
        self.volume_png.set(None);
        self.camera.set(Camera::default());
        self.volume_inflight.set_value(None);
        self.ortho_pending.set_value(None);
        self.volume_dirty.set_value(false);
        self.ortho_dirty.set_value(false);
        self.channel_tile_dirty.set_value(false);
        self.update_busy();
        true
    }

    pub fn close_tab(self, name: String) {
        let active = self.dataset.get_untracked().as_ref() == Some(&name);
        if active && !self.close() {
            return;
        }
        self.open_datasets
            .update(|datasets| datasets.retain(|dataset| dataset != &name));
        self.tab_cache.update_value(|tabs| {
            tabs.remove(&name);
        });
        if active {
            if let Some(next) = self.open_datasets.get_untracked().last().cloned() {
                self.open(next);
            } else {
                self.workspace_page.set(WorkspacePage::Datasets);
                update_workspace_url(WorkspacePage::Datasets, None, None);
            }
        }
    }

    fn show_jobs(self) {
        self.workspace_page.set(WorkspacePage::Jobs);
        update_workspace_url(WorkspacePage::Jobs, None, None);
        self.refresh_jobs();
    }

    fn show_analysis(self) {
        self.workspace_page.set(WorkspacePage::Analysis);
        let selected = self
            .selected_collection
            .get_untracked()
            .map(|collection| collection.id.0);
        update_workspace_url(WorkspacePage::Analysis, selected.as_deref(), None);
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<Vec<CollectionSummary>>(&collections_url(&origin)).await {
                Ok(collections) => self.collections.set(collections),
                Err(message) => self.fail(message),
            }
        });
    }

    fn open_collection(self, id: String) {
        self.workspace_page.set(WorkspacePage::Analysis);
        update_workspace_url(WorkspacePage::Analysis, Some(&id), None);
        self.status.set(format!("Opening analysis {id}…"));
        self.analysis_embedding.set(None);
        self.analysis_selected_object.set(None);
        self.analysis_located_object.set(None);
        self.analysis_selected_objects.set(Vec::new());
        self.analysis_predicates.set(Vec::new());
        self.analysis_histogram.set(None);
        self.analysis_grouped_histogram.set(None);
        self.analysis_histogram_column.set(None);
        self.analysis_color_column.set(None);
        self.analysis_pending_selection.set_value(Vec::new());
        self.analysis_embedding_axes.set(Vec::new());
        self.analysis_embedding_3d.set(false);
        self.analysis_embedding_camera.set([0.65, -0.45, 1.0]);
        self.analysis_scree_open.set(false);
        if let Some(cache) = load_analysis_workspace_cache(&id) {
            self.analysis_predicates.set(cache.predicates);
            self.analysis_color_column.set(cache.color_column);
            self.analysis_histogram_column.set(cache.histogram_column);
            self.analysis_pending_selection
                .set_value(cache.selected_objects);
            self.analysis_embedding_axes.set(cache.axes);
            self.analysis_embedding_3d.set(cache.view_3d);
        }
        self.analysis_embedding_loading.set(true);
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<CollectionManifest>(&collection_url(&origin, &id)).await {
                Ok(manifest) => {
                    self.status
                        .set(format!("{} observations", manifest.observation_count));
                    let embedding = manifest.embeddings.first().map(|item| item.id.0.clone());
                    let first_measurement = manifest
                        .columns
                        .iter()
                        .find(|column| column.role == CollectionColumnRole::Measurement)
                        .map(|column| column.name.clone());
                    if self.analysis_histogram_column.get_untracked().is_none() {
                        self.analysis_histogram_column
                            .set(first_measurement.clone());
                    }
                    let stored_axes = manifest
                        .embeddings
                        .first()
                        .map(|embedding| embedding.coordinate_columns.clone())
                        .unwrap_or_default();
                    let mut axes = self.analysis_embedding_axes.get_untracked();
                    let wanted = if self.analysis_embedding_3d.get_untracked() {
                        3
                    } else {
                        2
                    };
                    if axes.len() != wanted
                        || axes.iter().any(|axis| !stored_axes.contains(axis))
                        || axes.iter().collect::<HashSet<_>>().len() != axes.len()
                    {
                        axes = stored_axes.iter().take(wanted).cloned().collect();
                    }
                    if axes.len() < 3 {
                        self.analysis_embedding_3d.set(false);
                    }
                    self.analysis_embedding_axes.set(axes.clone());
                    self.selected_collection.set(Some(manifest));
                    if let Some(embedding) = embedding {
                        let request = CollectionEmbeddingQuery {
                            embedding_id: EmbeddingId(embedding),
                            limit: 100_000,
                            predicates: self.analysis_predicates.get_untracked(),
                            color_column: self.analysis_color_column.get_untracked(),
                            axes,
                        };
                        match post_json::<EmbeddingSample, _>(
                            &collection_embedding_query_url(&origin, &id),
                            &request,
                        )
                        .await
                        {
                            Ok(sample) => {
                                let pending = self.analysis_pending_selection.get_value();
                                let selected = sample
                                    .points
                                    .iter()
                                    .filter(|point| pending.contains(&point.object))
                                    .cloned()
                                    .collect::<Vec<_>>();
                                self.analysis_selected_object.set(selected.last().cloned());
                                self.analysis_selected_objects.set(selected);
                                self.analysis_embedding.set(Some(Arc::new(sample)));
                            }
                            Err(message) => self.fail(message),
                        }
                    }
                    if let Some(column) = self
                        .analysis_histogram_column
                        .get_untracked()
                        .or(first_measurement)
                    {
                        self.load_analysis_histogram(column);
                    }
                }
                Err(message) => self.fail(message),
            }
            self.analysis_embedding_loading.set(false);
        });
    }

    fn refresh_analysis_query(self) {
        let Some(collection) = self.selected_collection.get_untracked() else {
            return;
        };
        let Some(embedding) = collection.embeddings.first() else {
            return;
        };
        let request = CollectionEmbeddingQuery {
            embedding_id: embedding.id.clone(),
            limit: 100_000,
            predicates: self.analysis_predicates.get_untracked(),
            color_column: self.analysis_color_column.get_untracked(),
            axes: self.analysis_embedding_axes.get_untracked(),
        };
        let url = collection_embedding_query_url(&self.origin.get_untracked(), &collection.id.0);
        self.analysis_embedding_loading.set(true);
        spawn_local(async move {
            match post_json::<EmbeddingSample, _>(&url, &request).await {
                Ok(sample) => {
                    let selected_objects = self
                        .analysis_selected_objects
                        .get_untracked()
                        .into_iter()
                        .map(|point| point.object)
                        .collect::<HashSet<_>>();
                    let selected = sample
                        .points
                        .iter()
                        .filter(|point| selected_objects.contains(&point.object))
                        .cloned()
                        .collect::<Vec<_>>();
                    self.analysis_selected_object.set(selected.last().cloned());
                    self.analysis_selected_objects.set(selected);
                    self.analysis_embedding.set(Some(Arc::new(sample)));
                }
                Err(message) => self.fail(message),
            }
            self.analysis_embedding_loading.set(false);
        });
    }

    fn set_analysis_projection(
        self,
        view_3d: bool,
        axis_index: Option<usize>,
        axis: Option<String>,
    ) {
        let Some(collection) = self.selected_collection.get_untracked() else {
            return;
        };
        let Some(embedding) = collection.embeddings.first() else {
            return;
        };
        let wanted = if view_3d && embedding.coordinate_columns.len() >= 3 {
            3
        } else {
            2
        };
        let mut axes = self.analysis_embedding_axes.get_untracked();
        while axes.len() < wanted {
            if let Some(next) = embedding
                .coordinate_columns
                .iter()
                .find(|column| !axes.contains(column))
            {
                axes.push(next.clone());
            } else {
                break;
            }
        }
        axes.truncate(wanted);
        if let (Some(index), Some(axis)) = (axis_index, axis) {
            if index < axes.len()
                && embedding.coordinate_columns.contains(&axis)
                && !axes
                    .iter()
                    .enumerate()
                    .any(|(other, selected)| other != index && selected == &axis)
            {
                axes[index] = axis;
            }
        }
        self.analysis_embedding_3d.set(wanted == 3);
        self.analysis_embedding_axes.set(axes);
        self.analysis_embedding_camera.set([0.65, -0.45, 1.0]);
        self.refresh_analysis_query();
        self.save_analysis_workspace();
    }

    fn refresh_analysis_metadata(self) {
        let Some(collection) = self.selected_collection.get_untracked() else {
            return;
        };
        let id = collection.id.0;
        let url = collection_refresh_metadata_url(&self.origin.get_untracked(), &id);
        self.status.set("Refreshing image metadata…".into());
        spawn_local(async move {
            match post_json::<CollectionManifest, _>(&url, &serde_json::json!({})).await {
                Ok(manifest) => {
                    self.selected_collection.set(Some(manifest));
                    self.status.set("Image metadata refreshed".into());
                    self.refresh_analysis_query();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn load_analysis_histogram(self, column: String) {
        let Some(collection) = self.selected_collection.get_untracked() else {
            return;
        };
        self.analysis_histogram_column.set(Some(column.clone()));
        self.refresh_analysis_split_histograms();
        let histogram_column = column.clone();
        let request = CollectionHistogramRequest {
            column,
            bins: 64,
            predicates: self
                .analysis_predicates
                .get_untracked()
                .into_iter()
                .filter(|predicate| predicate.column != histogram_column)
                .collect(),
            group_by: None,
        };
        let url = collection_histogram_query_url(&self.origin.get_untracked(), &collection.id.0);
        spawn_local(async move {
            match post_json::<CollectionHistogram, _>(&url, &request).await {
                Ok(histogram) => self.analysis_histogram.set(Some(histogram)),
                Err(message) => self.fail(message),
            }
        });
    }

    /// The color column, when it is categorical with few enough categories to split by.
    fn analysis_split_color_column(self) -> Option<newvolim_protocol::CollectionColumn> {
        let selected = self.analysis_color_column.get();
        self.selected_collection.get()?.columns.into_iter().find(|column| {
            Some(column.name.as_str()) == selected.as_deref()
                && matches!(column.data_type, CollectionColumnType::Categorical | CollectionColumnType::Boolean)
                && (2..=12).contains(&column.categories.len())
        })
    }

    /// Reload the split histograms after the measure, color or gates change, or drop them while
    /// splitting is off or the color cannot be split by.
    fn refresh_analysis_split_histograms(self) {
        if self.analysis_split_histograms.get_untracked()
            && untrack(|| self.analysis_split_color_column()).is_some()
        {
            self.load_analysis_grouped_histogram();
        } else {
            self.analysis_grouped_histogram.set(None);
        }
    }

    fn load_analysis_grouped_histogram(self) {
        let (Some(collection), Some(column), Some(group_by)) = (
            self.selected_collection.get_untracked(),
            self.analysis_histogram_column.get_untracked(),
            self.analysis_color_column.get_untracked(),
        ) else {
            return;
        };
        let request = CollectionHistogramRequest {
            column: column.clone(),
            bins: 64,
            predicates: self
                .analysis_predicates
                .get_untracked()
                .into_iter()
                .filter(|predicate| predicate.column != column)
                .collect(),
            group_by: Some(group_by),
        };
        let url = collection_histogram_query_url(&self.origin.get_untracked(), &collection.id.0);
        self.analysis_grouped_histogram_loading.set(true);
        self.analysis_grouped_histogram.set(None);
        spawn_local(async move {
            match post_json::<CollectionHistogram, _>(&url, &request).await {
                Ok(histogram) => self.analysis_grouped_histogram.set(Some(histogram)),
                Err(message) => self.fail(message),
            }
            self.analysis_grouped_histogram_loading.set(false);
        });
    }

    fn clear_label_selection(self) {
        self.label_layers.update(|layers| {
            for layer in layers {
                layer.selected = None;
                layer.additional_selected.clear();
                layer.isolate = false;
                layer.merge_pick = None;
            }
        });
        self.proofread.update(|state| {
            state.selected = None;
            state.selected_fragments = None;
        });
        self.feature_generation
            .update(|value| *value = value.wrapping_add(1));
        self.object_marker_cache.set_value(None);
        self.request_volume();
    }

    fn set_analysis_range(self, column: String, range: Option<[f64; 2]>) {
        self.analysis_predicates.update(|predicates| {
            predicates.retain(|predicate| predicate.column != column);
            if let Some([minimum, maximum]) = range.filter(|range| range[0] <= range[1]) {
                predicates.push(CollectionRangePredicate {
                    column: column.clone(),
                    minimum,
                    maximum,
                });
            }
        });
        self.refresh_analysis_query();
        self.load_analysis_histogram(column);
        self.save_analysis_workspace();
    }

    fn set_analysis_embedding_rectangle(
        self,
        x_column: String,
        y_column: String,
        x_range: [f64; 2],
        y_range: [f64; 2],
        additive: bool,
    ) {
        self.analysis_predicates.update(|predicates| {
            if !additive {
                predicates.clear();
            }
            predicates
                .retain(|predicate| predicate.column != x_column && predicate.column != y_column);
            predicates.push(CollectionRangePredicate {
                column: x_column,
                minimum: x_range[0].min(x_range[1]),
                maximum: x_range[0].max(x_range[1]),
            });
            predicates.push(CollectionRangePredicate {
                column: y_column,
                minimum: y_range[0].min(y_range[1]),
                maximum: y_range[0].max(y_range[1]),
            });
        });
        self.refresh_analysis_query();
        if let Some(column) = self.analysis_histogram_column.get_untracked() {
            self.load_analysis_histogram(column);
        }
        self.save_analysis_workspace();
    }

    fn select_analysis_point(self, point: EmbeddingPoint, additive: bool) {
        if additive {
            self.analysis_selected_objects.update(|selected| {
                if let Some(index) = selected
                    .iter()
                    .position(|candidate| candidate.object == point.object)
                {
                    selected.remove(index);
                } else {
                    selected.push(point.clone());
                }
            });
        } else {
            self.analysis_selected_objects.set(vec![point.clone()]);
        }
        let primary = self
            .analysis_selected_objects
            .get_untracked()
            .last()
            .cloned();
        self.analysis_selected_object.set(primary.clone());
        self.analysis_located_object.set(None);
        self.save_analysis_workspace();
        let (Some(primary), Some(collection)) = (primary, self.selected_collection.get_untracked())
        else {
            return;
        };
        let url = collection_object_lookup_url(&self.origin.get_untracked(), &collection.id.0);
        let request = ObservationLookupRequest {
            objects: vec![primary.object],
        };
        spawn_local(async move {
            match post_json::<Vec<LocatedObject>, _>(&url, &request).await {
                Ok(located) => self.analysis_located_object.set(located.into_iter().next()),
                Err(message) => self.fail(message),
            }
        });
    }

    fn save_analysis_workspace(self) {
        let Some(collection) = self.selected_collection.get_untracked() else {
            return;
        };
        let cache = AnalysisWorkspaceCache {
            version: ANALYSIS_WORKSPACE_CACHE_VERSION,
            collection_id: collection.id.0.clone(),
            predicates: self.analysis_predicates.get_untracked(),
            color_column: self.analysis_color_column.get_untracked(),
            histogram_column: self.analysis_histogram_column.get_untracked(),
            selected_objects: self
                .analysis_selected_objects
                .get_untracked()
                .into_iter()
                .map(|point| point.object)
                .collect(),
            axes: self.analysis_embedding_axes.get_untracked(),
            view_3d: self.analysis_embedding_3d.get_untracked(),
        };
        if let (Ok(Some(storage)), Ok(value)) =
            (window().local_storage(), serde_json::to_string(&cache))
        {
            let _ = storage.set_item(&analysis_workspace_cache_key(&cache.collection_id), &value);
        }
    }

    fn show_plates(self) {
        self.workspace_page.set(WorkspacePage::Plates);
        self.plate_error.set(None);
        update_workspace_url(WorkspacePage::Plates, None, None);
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<Vec<PlateListEntry>>(&plates_url(&origin)).await {
                Ok(plates) => self.plates.set(plates),
                Err(message) => self.plate_error.set(Some(message)),
            }
        });
    }

    fn open_plate(self, id: String) {
        self.workspace_page.set(WorkspacePage::Plates);
        self.plate_loading.set(true);
        self.plate_error.set(None);
        self.selected_plate_well.set(None);
        update_workspace_url(WorkspacePage::Plates, Some(&id), None);
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<PlateDetail>(&plate_url(&origin, &id)).await {
                Ok(plate) => {
                    self.selected_plate_well.set(
                        plate
                            .wells
                            .first()
                            .map(|well| (well.row.clone(), well.column.clone())),
                    );
                    self.selected_plate.set(Some(plate));
                }
                Err(message) => self.plate_error.set(Some(message)),
            }
            self.plate_loading.set(false);
        });
    }

    /// Move between populated wells along the plate grid. Empty coordinates are skipped so the
    /// inspector always continues to describe a real well.
    fn move_plate_well(self, row_delta: i32, column_delta: i32) {
        let Some(plate) = self.selected_plate.get_untracked() else {
            return;
        };
        let current = self.selected_plate_well.get_untracked().or_else(|| {
            plate
                .wells
                .first()
                .map(|well| (well.row.clone(), well.column.clone()))
        });
        let Some((current_row, current_column)) = current else {
            return;
        };
        let Some(row_index) = plate.rows.iter().position(|row| row == &current_row) else {
            return;
        };
        let Some(column_index) = plate
            .columns
            .iter()
            .position(|column| column == &current_column)
        else {
            return;
        };
        let next = plate
            .wells
            .iter()
            .filter_map(|well| {
                let row = plate.rows.iter().position(|value| value == &well.row)?;
                let column = plate
                    .columns
                    .iter()
                    .position(|value| value == &well.column)?;
                let distance = if row_delta != 0
                    && column == column_index
                    && row != row_index
                    && (row_delta > 0) == (row > row_index)
                {
                    row.abs_diff(row_index)
                } else if column_delta != 0
                    && row == row_index
                    && column != column_index
                    && (column_delta > 0) == (column > column_index)
                {
                    column.abs_diff(column_index)
                } else {
                    return None;
                };
                Some((distance, well.row.clone(), well.column.clone()))
            })
            .min_by_key(|(distance, _, _)| *distance);
        if let Some((_, row, column)) = next {
            self.selected_plate_well.set(Some((row, column)));
            request_animation_frame(|| {
                if let Ok(Some(cell)) = document().query_selector(".plate-well.selected") {
                    cell.scroll_into_view();
                }
            });
        }
    }

    fn refresh_jobs(self) {
        if self.jobs_refresh_inflight.get_value() {
            return;
        }
        self.jobs_refresh_inflight.set_value(true);
        let origin = self.origin.get_untracked();
        let selected_id = self
            .selected_job
            .get_untracked()
            .map(|detail| detail.summary.id);
        spawn_local(async move {
            let jobs = get_json::<Vec<JobSummary>>(&jobs_url(&origin)).await;
            let definitions =
                get_json::<Vec<JobDefinitionSummary>>(&job_definitions_url(&origin)).await;
            let output_roots =
                get_json::<Vec<JobOutputRootSummary>>(&job_output_roots_url(&origin)).await;
            let datasets = get_json::<DatasetList>(&datasets_url(&origin)).await;
            let models = get_json::<Vec<SegmentationModelRevision>>(&models_url(&origin)).await;
            match (jobs, definitions, output_roots, datasets, models) {
                (Ok(jobs), Ok(definitions), Ok(output_roots), Ok(datasets), Ok(models)) => {
                    let active_preview = self
                        .job_label_preview
                        .get_untracked()
                        .map(|preview| preview.job_id);
                    let active_preview_state = active_preview
                        .as_ref()
                        .and_then(|id| jobs.iter().find(|job| &job.id == id).map(|job| job.state));
                    let newly_published = jobs
                        .iter()
                        .filter(|job| {
                            job.state == JobLifecycleState::Succeeded
                                && job.definition_id == "sam.whole-image"
                        })
                        .filter_map(|job| {
                            if self.job_outputs_seen.get_value().contains(&job.id) {
                                None
                            } else {
                                self.job_outputs_seen.update_value(|seen| {
                                    seen.insert(job.id.clone());
                                });
                                Some(job.input_dataset.clone())
                            }
                        })
                        .collect::<Vec<_>>();
                    self.track_pyramid_job(&jobs);
                    self.jobs.set(jobs);
                    self.job_definitions.set(definitions);
                    self.job_output_roots.set(output_roots);
                    self.segmentation_models.set(models);
                    self.apply_dataset_list(datasets);
                    if let Some(id) = active_preview {
                        if matches!(
                            active_preview_state,
                            Some(
                                JobLifecycleState::Starting
                                    | JobLifecycleState::Running
                                    | JobLifecycleState::Paused
                                    | JobLifecycleState::AwaitingReview
                            )
                        ) {
                            if active_preview_state == Some(JobLifecycleState::AwaitingReview) {
                                if let Ok(preview) = get_json::<JobLabelPreviewSummary>(
                                    &job_label_preview_url(&origin, &id),
                                )
                                .await
                                {
                                    self.job_label_preview.set(Some(preview));
                                }
                            }
                            self.tile_generation
                                .update(|value| *value = value.wrapping_add(1));
                        } else {
                            self.job_label_preview.set(None);
                        }
                    }
                    if self.dataset.get_untracked().as_ref().is_some_and(|active| {
                        newly_published.iter().any(|dataset| dataset == active)
                    }) {
                        self.refresh_features();
                    }
                    if let Some(id) = selected_id {
                        self.select_job(id);
                    }
                }
                (Err(message), _, _, _, _)
                | (_, Err(message), _, _, _)
                | (_, _, Err(message), _, _)
                | (_, _, _, Err(message), _)
                | (_, _, _, _, Err(message)) => self.fail(message),
            }
            self.jobs_refresh_inflight.set_value(false);
        });
    }

    fn set_model_alias(self, alias: String, revision_id: String) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        spawn_local(async move {
            match post_json::<Vec<SegmentationModelRevision>, _>(
                &model_aliases_url(&origin),
                &ModelAliasRequest { alias, revision_id },
            )
            .await
            {
                Ok(models) => self.segmentation_models.set(models),
                Err(message) => self.fail(message),
            }
        });
    }

    fn set_model_archived(self, model_id: String, revision_id: String, archived: bool) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        spawn_local(async move {
            match post_json::<Vec<SegmentationModelRevision>, _>(
                &model_archive_url(&origin, &model_id, &revision_id),
                &ModelArchiveRequest { archived },
            )
            .await
            {
                Ok(models) => self.segmentation_models.set(models),
                Err(message) => self.fail(message),
            }
        });
    }

    fn open_jobs_socket(self) {
        let generation = self.jobs_socket_generation.get_value().wrapping_add(1);
        self.jobs_socket_generation.set_value(generation);
        if let Some(socket) = self.jobs_socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        let url = jobs_socket_url(&self.origin.get_untracked());
        let Ok(ws) = web_sys::WebSocket::new(&url) else {
            return;
        };
        let socket = Rc::new(RefCell::new(Socket {
            ws: ws.clone(),
            open: false,
            queued: Vec::new(),
            _closures: Vec::new(),
        }));
        let mut closures = Vec::new();
        let on_open = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            self.refresh_jobs();
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        closures.push(on_open);
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            let Ok(event) = event.dyn_into::<web_sys::MessageEvent>() else {
                return;
            };
            if event
                .data()
                .as_string()
                .and_then(|text| serde_json::from_str::<JobNotification>(&text).ok())
                .is_some()
            {
                self.refresh_jobs();
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        closures.push(on_message);
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.jobs_socket_generation.get_value() != generation {
                return;
            }
            self.jobs_socket.set_value(None);
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(1_500).await;
                if self.jobs_socket_generation.get_value() == generation
                    && self
                        .auth_session
                        .get_untracked()
                        .is_some_and(|auth| !auth.required || auth.authenticated)
                {
                    self.open_jobs_socket();
                }
            });
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        closures.push(on_close);
        socket.borrow_mut()._closures = closures;
        self.jobs_socket.set_value(Some(socket));
    }

    /// Submit `dataset.build-pyramid` for `dataset` and follow it from the viewer.
    pub fn build_pyramid_job(self, dataset: String) {
        let origin = self.origin.get_untracked();
        let request = JobSubmission {
            definition_id: BUILD_PYRAMID_DEFINITION.into(),
            input_dataset: dataset.clone(),
            payload: serde_json::json!({}),
            output: JobOutputTarget::default(),
        };
        self.pyramid_job.set(Some(PyramidJobView {
            id: String::new(),
            dataset: dataset.clone(),
            state: JobLifecycleState::Accepted,
            percent: None,
            message: "Submitting…".into(),
        }));
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(summary) => {
                    self.pyramid_job.set(Some(PyramidJobView {
                        id: summary.id,
                        dataset,
                        state: summary.state,
                        percent: None,
                        message: summary.progress.message,
                    }));
                    self.refresh_jobs();
                }
                Err(message) => {
                    self.pyramid_job.set(None);
                    self.fail(message);
                }
            }
        });
    }

    /// Follow the viewer's pyramid job through a fresh job list: progress while it runs, and on
    /// success reopen the dataset (the server has already dropped its cached session).
    fn track_pyramid_job(self, jobs: &[JobSummary]) {
        let Some(tracked) = self.pyramid_job.get_untracked() else {
            return;
        };
        let Some(job) = jobs.iter().find(|job| job.id == tracked.id) else {
            return;
        };
        let active = !job.state.terminal();
        if job.state == JobLifecycleState::Succeeded {
            self.pyramid_job.set(None);
            self.notice
                .set(Some(format!("Pyramid built: {}", job.progress.message)));
            if self.dataset.get_untracked().as_deref() == Some(tracked.dataset.as_str()) {
                self.reload_dataset();
            }
            return;
        }
        self.pyramid_job.set(Some(PyramidJobView {
            state: job.state,
            message: job
                .error
                .clone()
                .unwrap_or_else(|| job.progress.message.clone()),
            ..tracked
        }));
        if active {
            let origin = self.origin.get_untracked();
            let id = job.id.clone();
            spawn_local(async move {
                if let Ok(Some(progress)) =
                    get_json::<Option<JobRunProgress>>(&job_progress_url(&origin, &id)).await
                {
                    self.pyramid_job.update(|view| {
                        if let Some(view) = view.as_mut().filter(|view| view.id == id) {
                            view.percent = Some(progress.percent);
                        }
                    });
                }
            });
        }
    }

    /// Reopen the current dataset from scratch: layers, pyramid shapes, tiles and both views.
    pub fn reload_dataset(self) {
        let Some(name) = self.dataset.get_untracked() else {
            return;
        };
        if self.close() {
            self.open(name);
        }
    }

    fn whole_image_sam_job(
        self,
        dataset: String,
        payload: SamWholeImageJobPayload,
        output: JobOutputTarget,
    ) {
        let origin = self.origin.get_untracked();
        let request = JobSubmission {
            definition_id: "sam.whole-image".into(),
            input_dataset: dataset,
            payload: serde_json::to_value(payload).unwrap_or_default(),
            output,
        };
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(_) => self.refresh_jobs(),
                Err(message) => self.fail(message),
            }
        });
    }

    fn train_sam_decoder_job(self, dataset: String, payload: TrainSamDecoderJobPayload) {
        self.submit_model_job(
            "model.train-sam-decoder",
            dataset,
            payload,
            JobOutputTarget::default(),
        );
    }

    fn measure_labels_job(
        self,
        dataset: String,
        payload: MeasureLabelsJobPayload,
        output: JobOutputTarget,
    ) {
        let origin = self.origin.get_untracked();
        let request = JobSubmission {
            definition_id: "labels.measure".into(),
            input_dataset: dataset,
            payload: serde_json::to_value(payload).unwrap_or_default(),
            output,
        };
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(_) => self.refresh_jobs(),
                Err(message) => self.fail(message),
            }
        });
    }

    fn cellpose_job(self, dataset: String, payload: CellposeJobPayload, output: JobOutputTarget) {
        self.submit_model_job("cellpose.segment", dataset, payload, output);
    }

    fn stardist_job(self, dataset: String, payload: StardistJobPayload, output: JobOutputTarget) {
        self.submit_model_job("stardist.segment", dataset, payload, output);
    }

    fn register_merge_job(
        self,
        dataset: String,
        payload: RegisterMergeJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_model_job("dataset.register-merge", dataset, payload, output);
    }

    fn build_collection_job(
        self,
        dataset: String,
        payload: BuildCollectionJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_model_job("analysis.build-collection", dataset, payload, output);
    }

    fn submit_model_job(
        self,
        definition: &str,
        dataset: String,
        payload: impl serde::Serialize,
        output: JobOutputTarget,
    ) {
        let origin = self.origin.get_untracked();
        let request = JobSubmission {
            definition_id: definition.into(),
            input_dataset: dataset,
            payload: serde_json::to_value(payload).unwrap_or_default(),
            output,
        };
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(_) => self.refresh_jobs(),
                Err(message) => self.fail(message),
            }
        });
    }

    fn select_job(self, id: String) {
        update_workspace_url(WorkspacePage::Jobs, None, Some(&id));
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let detail = get_json::<JobDetail>(&job_url(&origin, &id)).await;
            let progress =
                get_json::<Option<JobRunProgress>>(&job_progress_url(&origin, &id)).await;
            let events = get_json::<JobEventPage>(&job_events_url(&origin, &id, 0, 200)).await;
            let stdout =
                get_json::<JobLogSlice>(&job_log_url(&origin, &id, "stdout", 0, 1024 * 1024)).await;
            let stderr =
                get_json::<JobLogSlice>(&job_log_url(&origin, &id, "stderr", 0, 1024 * 1024)).await;
            match detail {
                Ok(detail) => {
                    self.selected_job.set(Some(detail));
                    self.selected_job_progress.set(progress.unwrap_or(None));
                    self.selected_job_events
                        .set(events.map(|page| page.events).unwrap_or_default());
                    self.selected_job_stdout
                        .set(stdout.map(|slice| slice.text).unwrap_or_default());
                    self.selected_job_stderr
                        .set(stderr.map(|slice| slice.text).unwrap_or_default());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn download_job_log(self, id: String, stream: &'static str) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<JobLogSlice>(&job_log_url(&origin, &id, stream, 0, 1024 * 1024)).await
            {
                Ok(slice) => {
                    if let Err(message) = download_bytes(
                        slice.text.as_bytes(),
                        &format!("rozt-job-{id}-{stream}.log"),
                    ) {
                        self.fail(message);
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn open_job_label_preview(self, id: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<JobLabelPreviewSummary>(&job_label_preview_url(&origin, &id)).await {
                Ok(preview) => {
                    let level_zero_tiles = preview.shape_xyz[0].div_ceil(512) as u64
                        * preview.shape_xyz[1].div_ceil(512) as u64;
                    self.open(preview.input_dataset.clone());
                    self.job_label_preview.set(Some(preview));
                    self.tile_generation
                        .update(|value| *value = value.wrapping_add(1));
                    self.status.set(if level_zero_tiles > 64 {
                        "SAM preview opened; zoom in to load completed regions (at most 64 live tiles at once)".into()
                    } else {
                        "Showing the staged SAM result; Publish or Reject it from Jobs".into()
                    });
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn job_action(self, id: String, action: &'static str) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let result =
                post_json::<JobSummary, _>(&job_action_url(&origin, &id, action), &()).await;
            match result {
                Ok(_) => {
                    if self
                        .job_label_preview
                        .get_untracked()
                        .as_ref()
                        .is_some_and(|preview| preview.job_id == id)
                    {
                        self.job_label_preview.set(None);
                        self.tile_generation
                            .update(|value| *value = value.wrapping_add(1));
                    }
                    self.selected_job.set(None);
                    self.selected_job_progress.set(None);
                    self.refresh_jobs();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn clear_job(self, id: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match delete_request(&job_url(&origin, &id)).await {
                Ok(()) => {
                    self.selected_job.set(None);
                    self.selected_job_progress.set(None);
                    self.refresh_jobs();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn clear_completed_jobs(self) {
        let origin = self.origin.get_untracked();
        let ids = self
            .jobs
            .get_untracked()
            .into_iter()
            .filter(|job| job.state.terminal())
            .map(|job| job.id)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        spawn_local(async move {
            for id in ids {
                if let Err(message) = delete_request(&job_url(&origin, &id)).await {
                    self.fail(message);
                    self.refresh_jobs();
                    return;
                }
            }
            self.selected_job.set(None);
            self.selected_job_progress.set(None);
            self.refresh_jobs();
        });
    }

    fn remember_sam_prompts(self) {
        let current = self.sam_prompts.get_untracked();
        self.sam_prompt_undo.update(|history| {
            history.push(current);
            if history.len() > 100 {
                history.remove(0);
            }
        });
    }

    fn edit_sam_prompts(self, edit: impl FnOnce(&mut SamPromptSet)) {
        self.remember_sam_prompts();
        self.sam_prompt_redo.set(Vec::new());
        self.sam_preview.set(None);
        self.error.set(None);
        // `SamPromptSet::z` is the index along the work area's cut axis. The name is retained
        // for wire compatibility, but XZ cuts on Y and YZ cuts on X. Using XYZ axis 2 here made
        // every side-plane edit fail durable work-area validation and left Preview racing stale
        // prompts/model state.
        let z = self
            .sam_work_area
            .get_untracked()
            .map(|area| area.z)
            .unwrap_or_else(|| self.crosshair.get_untracked()[Axis3::Z.index()]);
        self.sam_prompts.update(|prompts| {
            prompts.revision = prompts.revision.wrapping_add(1);
            prompts.z = z;
            edit(prompts);
        });
        self.queue_sam_work_area_save();
        self.status.set("SAM prompts changed; saving…".into());
    }

    fn undo_sam_prompt(self) {
        let mut history = self.sam_prompt_undo.get_untracked();
        if let Some(previous) = history.pop() {
            self.sam_prompt_undo.set(history);
            self.sam_prompt_redo
                .update(|redo| redo.push(self.sam_prompts.get_untracked()));
            self.sam_prompts.set(previous);
            self.sam_preview.set(None);
            self.queue_sam_work_area_save();
            self.status.set("SAM prompts changed; press Preview".into());
        }
    }

    fn redo_sam_prompt(self) {
        let mut redo = self.sam_prompt_redo.get_untracked();
        if let Some(next) = redo.pop() {
            self.sam_prompt_redo.set(redo);
            self.sam_prompt_undo
                .update(|history| history.push(self.sam_prompts.get_untracked()));
            self.sam_prompts.set(next);
            self.sam_preview.set(None);
            self.queue_sam_work_area_save();
            self.status.set("SAM prompts changed; press Preview".into());
        }
    }

    fn clear_sam_prompts(self) {
        if let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            self.sam_work_area.get_untracked(),
        ) {
            let origin = self.origin.get_untracked();
            spawn_local(async move {
                match delete_json::<SamWorkArea>(&sam_work_area_prompts_url(
                    &origin, &dataset, &area.id,
                ))
                .await
                {
                    Ok(cleared) => {
                        self.sam_work_areas_generation
                            .update_value(|generation| *generation = generation.wrapping_add(1));
                        self.sam_prompts.set(cleared.prompts.clone());
                        self.sam_mask_session.set(Some(cleared.mask.clone()));
                        self.sam_mask_tiles.set_value(HashMap::new());
                        self.sam_preview.set(None);
                        self.sam_work_area.set(Some(cleared.clone()));
                        self.sam_work_areas.update(|areas| {
                            if let Some(item) = areas.iter_mut().find(|item| item.id == cleared.id)
                            {
                                *item = cleared;
                            }
                        });
                        self.annotation_draft.set(Vec::new());
                        self.status.set("SAM work area cleared".into());
                    }
                    Err(message) => self.fail(message),
                }
            });
            return;
        }
        self.discard_sam_mask_session();
        self.edit_sam_prompts(|prompts| {
            prompts.points.clear();
            prompts.boxes.clear();
            prompts.mask_strokes.clear();
        });
        self.annotation_draft.set(Vec::new());
    }

    fn delete_sam_point(self, index: usize) {
        if index >= self.sam_prompts.get_untracked().points.len() {
            return;
        }
        self.edit_sam_prompts(|prompts| {
            prompts.points.remove(index);
        });
        self.status.set("SAM point deleted; press Preview".into());
    }

    fn discard_sam_mask_session(self) {
        let session = self.sam_mask_session.get_untracked();
        self.sam_mask_session.set(None);
        self.sam_mask_tiles.set_value(HashMap::new());
        let (Some(session), Some(dataset)) = (session, self.dataset.get_untracked()) else {
            return;
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let _ = delete_request(&sam_mask_session_url(&origin, &dataset, &session.id)).await;
        });
    }

    fn finish_sam_polygon(self) {
        let points = self.annotation_draft.get_untracked();
        self.annotation_draft.set(Vec::new());
        if points.len() < 3 {
            return;
        }
        self.edit_sam_prompts(|prompts| {
            prompts.mask_strokes.push(SamMaskStroke {
                mode: SamMaskMode::Add,
                shape: SamMaskShape::Polygon,
                radius_level_zero: 0.0,
                points,
            });
        });
    }

    async fn sam_wire_prompts(
        self,
        origin: &str,
        dataset: &str,
        mut prompts: SamPromptSet,
    ) -> Result<SamPromptSet, String> {
        if prompts.mask_strokes.is_empty() {
            if self.sam_work_area.get_untracked().is_some() {
                prompts.mask_session =
                    self.sam_mask_session
                        .get_untracked()
                        .map(|session| SamMaskSessionRef {
                            id: session.id,
                            revision: session.revision,
                        });
                return Ok(prompts);
            }
            if let Some(session) = self.sam_mask_session.get_untracked() {
                delete_request(&sam_mask_session_url(origin, dataset, &session.id)).await?;
                self.sam_mask_session.set(None);
                self.sam_mask_tiles.set_value(HashMap::new());
            }
            prompts.mask_session = None;
            return Ok(prompts);
        }

        let shape = self
            .voxel_shape
            .get_untracked()
            .ok_or("image dimensions are unavailable for the SAM mask")?;
        let plane = self
            .sam_work_area
            .get_untracked()
            .map(|area| area.plane)
            .unwrap_or(Plane::Xy);
        let (h_axis, v_axis, _) = plane.axes();
        let plane_shape = [shape[h_axis], shape[v_axis]];
        let wanted = rasterize_sam_mask_tiles(&prompts.mask_strokes, plane_shape);
        let mut state = self.sam_mask_session.get_untracked();
        if state.as_ref().is_some_and(|session| session.z != prompts.z) {
            if let Some(old) = state.take() {
                let _ = delete_request(&sam_mask_session_url(origin, dataset, &old.id)).await;
            }
            self.sam_mask_session.set(None);
            self.sam_mask_tiles.set_value(HashMap::new());
        }
        if state.is_none() {
            state = Some(
                post_json::<SamMaskSessionState, _>(
                    &sam_mask_sessions_url(origin, dataset),
                    &SamMaskSessionCreate { z: prompts.z },
                )
                .await?,
            );
            self.sam_mask_tiles.set_value(HashMap::new());
        }
        let mut state = state.expect("SAM mask session was created");
        let previous = self.sam_mask_tiles.get_value();
        let mut changed = wanted
            .keys()
            .chain(previous.keys())
            .copied()
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|key| wanted.get(key) != previous.get(key))
            .collect::<Vec<_>>();
        changed.sort_unstable_by_key(|&(x, y)| (y, x));

        for keys in changed.chunks(256) {
            let mut tiles = Vec::with_capacity(keys.len());
            let mut planes = Vec::with_capacity(keys.len());
            for &(tile_x, tile_y) in keys {
                let width = plane_shape[0]
                    .saturating_sub(tile_x.saturating_mul(SAM_MASK_TILE_SIDE))
                    .min(SAM_MASK_TILE_SIDE);
                let height = plane_shape[1]
                    .saturating_sub(tile_y.saturating_mul(SAM_MASK_TILE_SIDE))
                    .min(SAM_MASK_TILE_SIDE);
                if width == 0 || height == 0 {
                    continue;
                }
                let bytes = ((u64::from(width) * u64::from(height) + 7) / 8) as usize;
                tiles.push(SamMaskTileDescriptor {
                    tile_x,
                    tile_y,
                    width,
                    height,
                });
                planes.push(wanted.get(&(tile_x, tile_y)).cloned().unwrap_or_else(|| {
                    SamMaskTilePlanes {
                        foreground: vec![0; bytes],
                        background: vec![0; bytes],
                    }
                }));
            }
            if tiles.is_empty() {
                continue;
            }
            let encoded = encode_sam_mask_patch(&SamMaskPatch {
                header: SamMaskPatchHeader {
                    expected_revision: state.revision,
                    z: prompts.z,
                    tile_size: SAM_MASK_TILE_SIDE,
                    tiles,
                },
                planes,
            })?;
            match patch_binary::<SamMaskSessionState>(
                &sam_mask_session_url(origin, dataset, &state.id),
                SAM_MASK_PATCH_CONTENT_TYPE,
                encoded,
            )
            .await
            {
                Ok(next) => state = next,
                Err(message) => {
                    if self.sam_work_area.get_untracked().is_none() {
                        let _ =
                            delete_request(&sam_mask_session_url(origin, dataset, &state.id)).await;
                        self.sam_mask_session.set(None);
                        self.sam_mask_tiles.set_value(HashMap::new());
                    }
                    return Err(message);
                }
            }
        }
        self.sam_mask_tiles.set_value(wanted);
        self.sam_mask_session.set(Some(state.clone()));
        prompts.mask_session = Some(SamMaskSessionRef {
            id: state.id.clone(),
            revision: state.revision,
        });
        self.sam_prompts.update(|current| {
            current.mask_session = Some(SamMaskSessionRef {
                id: state.id.clone(),
                revision: state.revision,
            });
        });
        if let Some(mut area) = self.sam_work_area.get_untracked() {
            self.sam_work_areas_generation
                .update_value(|generation| *generation = generation.wrapping_add(1));
            area.mask = state.clone();
            area.prompts.mask_session = self.sam_prompts.get_untracked().mask_session;
            self.sam_work_area.set(Some(area.clone()));
            self.sam_work_areas.update(|areas| {
                if let Some(item) = areas.iter_mut().find(|item| item.id == area.id) {
                    *item = area;
                }
            });
        }
        prompts.mask_strokes.clear();
        Ok(prompts)
    }

    fn request_sam_preview(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let Some(area) = self.sam_work_area.get_untracked() else {
            self.fail("Draw or select a SAM work area before Preview");
            return;
        };
        let prompts = self.sam_prompts.get_untracked();
        let local_state_not_acknowledged = area.prompts != prompts
            || area.model_revision_id != self.sam_model_revision_id.get_untracked();
        if self.sam_area_save_inflight.get_untracked()
            || self.sam_area_save_dirty.get_untracked()
            || local_state_not_acknowledged
        {
            self.sam_preview_after_save.set_value(true);
            self.sam_inference.set(true);
            self.status
                .set("Saving SAM prompts, then updating the preview…".into());
            if !self.sam_area_save_inflight.get_untracked() {
                self.sam_area_save_dirty.set(true);
                self.save_sam_work_area();
            }
            return;
        }
        if !sam_prompts_can_preview(&prompts)
            && !self
                .sam_mask_session
                .get_untracked()
                .is_some_and(|session| session.tile_count > 0)
        {
            self.fail("Place a positive point, box, or label before Preview");
            return;
        }
        let revision = prompts.revision;
        let image_recipe_revision = self
            .sam_work_area
            .get_untracked()
            .map(|area| area.image_recipe.revision)
            .unwrap_or_else(|| self.tile_generation.get_untracked());
        self.error.set(None);
        self.sam_inference.set(true);
        self.status.set("Updating SAM preview…".into());
        spawn_local(async move {
            let prompts = match self.sam_wire_prompts(&origin, &dataset, prompts).await {
                Ok(prompts) => prompts,
                Err(message) => {
                    if revision == self.sam_prompts.get_untracked().revision {
                        self.sam_inference.set(false);
                        self.fail(message);
                    }
                    return;
                }
            };
            let request = SamPreviewRequest {
                prompts,
                plane: self
                    .sam_work_area
                    .get_untracked()
                    .map(|area| area.plane)
                    .unwrap_or_default(),
                image_recipe_revision,
                model_revision_id: self.sam_model_revision_id.get_untracked(),
                work_area_id: self.sam_work_area.get_untracked().map(|area| area.id),
            };
            match post_bytes(&sam_preview_url(&origin, &dataset), &request)
                .await
                .and_then(|bytes| decode_sam_preview_binary(&bytes))
            {
                Ok(response)
                    if response.prompt_revision == self.sam_prompts.get_untracked().revision =>
                {
                    self.sam_candidate.set(response.selected_candidate);
                    self.sam_preview.set(Some(response));
                    self.sam_inference.set(false);
                    self.status.set("SAM preview ready".into());
                    self.refresh_sam_work_areas();
                }
                Ok(_) => {
                    if revision == self.sam_prompts.get_untracked().revision {
                        self.sam_inference.set(false);
                    }
                }
                Err(message) => {
                    if revision == self.sam_prompts.get_untracked().revision {
                        self.sam_inference.set(false);
                        self.fail(message);
                    }
                }
            }
        });
    }

    fn start_sam_propagation(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let prompts = self.sam_prompts.get_untracked();
        let request = SamPropagationRequest {
            prompts,
            image_recipe_revision: self.tile_generation.get_untracked(),
            z_start: self.sam_z_start.get_untracked(),
            z_end: self.sam_z_end.get_untracked(),
            direction: self.sam_direction.get_untracked(),
            object_id: 1,
        };
        let generation = self
            .sam_propagation_generation
            .with_value(|value| value.wrapping_add(1));
        self.sam_propagation_generation.set_value(generation);
        self.sam_inference.set(true);
        self.sam_propagation_preview_z.set(None);
        self.sam_propagation_masks.set(Vec::new());
        self.status.set("Preparing SAM z propagation…".into());
        spawn_local(async move {
            let started = post_json::<SamPropagationStatus, _>(
                &sam_propagations_url(&origin, &dataset),
                &request,
            )
            .await;
            let mut status = match started {
                Ok(status) => status,
                Err(message) => {
                    self.sam_inference.set(false);
                    self.fail(message);
                    return;
                }
            };
            let id = status.id.clone();
            self.sam_propagation.set(Some(status.clone()));
            loop {
                if self.sam_propagation_generation.get_value() != generation {
                    return;
                }
                let current_z = self.crosshair.get_untracked()[2];
                let loaded = self.sam_propagation_masks.get_untracked();
                let next_z = status
                    .available_z
                    .iter()
                    .copied()
                    .find(|z| {
                        *z == current_z
                            && !loaded.iter().any(|(revision, loaded, _)| {
                                *revision == status.revision && loaded == z
                            })
                    })
                    .or_else(|| {
                        status.available_z.iter().copied().find(|z| {
                            !loaded.iter().any(|(revision, loaded, _)| {
                                *revision == status.revision && loaded == z
                            })
                        })
                    });
                if let Some(z) = next_z {
                    match get_bytes(&sam_propagation_slice_url(&origin, &dataset, &id, z))
                        .await
                        .and_then(|bytes| decode_sam_preview_binary(&bytes))
                    {
                        Ok(preview) => {
                            if let Some(mask) = preview
                                .candidates
                                .iter()
                                .find(|candidate| candidate.candidate == preview.selected_candidate)
                                .and_then(|candidate| candidate.mask.clone())
                            {
                                self.sam_propagation_masks.update(|masks| {
                                    masks.retain(|(_, loaded, _)| *loaded != z);
                                    masks.push((status.revision, z, mask));
                                    masks.sort_unstable_by_key(|(_, z, _)| *z);
                                });
                            }
                            if z == current_z {
                                self.sam_candidate.set(preview.selected_candidate);
                                self.sam_preview.set(Some(preview));
                                self.sam_propagation_preview_z.set(Some(z));
                            }
                        }
                        Err(message) => self.status.set(message),
                    }
                }
                self.sam_propagation.set(Some(status.clone()));
                self.status.set(format!(
                    "SAM z propagation: {}/{} slices ({:?})",
                    status.completed, status.total, status.state
                ));
                let all_previews_loaded = status.available_z.iter().all(|z| {
                    self.sam_propagation_masks
                        .get_untracked()
                        .iter()
                        .any(|(revision, loaded, _)| *revision == status.revision && loaded == z)
                });
                if status.state.terminal() && all_previews_loaded {
                    self.sam_inference.set(false);
                    if let Some(message) = status.error.clone() {
                        self.fail(message);
                    }
                    return;
                }
                gloo_timers::future::TimeoutFuture::new(if status.state.terminal() {
                    0
                } else {
                    250
                })
                .await;
                match get_json::<SamPropagationStatus>(&sam_propagation_url(&origin, &dataset, &id))
                    .await
                {
                    Ok(next) => status = next,
                    Err(message) => {
                        self.sam_inference.set(false);
                        self.fail(message);
                        return;
                    }
                }
            }
        });
    }

    fn correct_sam_propagation(self) {
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            self.sam_propagation.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let correction = SamPropagationCorrection {
            expected_revision: current.revision,
            prompts: self.sam_prompts.get_untracked(),
            direction: self.sam_direction.get_untracked(),
        };
        self.sam_inference.set(true);
        self.sam_propagation_preview_z.set(None);
        let generation = self
            .sam_propagation_generation
            .with_value(|value| value.wrapping_add(1));
        self.sam_propagation_generation.set_value(generation);
        spawn_local(async move {
            match post_json::<SamPropagationStatus, _>(
                &sam_propagation_correct_url(&origin, &dataset, &current.id),
                &correction,
            )
            .await
            {
                Ok(status) => {
                    // Keep the previous volume preview visible and replace its slices as the
                    // corrected revision arrives. The current slice is fetched first.
                    let current_z = self.crosshair.get_untracked()[2];
                    self.sam_propagation.set(Some(status.clone()));
                    let mut slices = status.available_z.clone();
                    slices.sort_unstable_by_key(|z| (*z != current_z, *z));
                    for z in slices {
                        if self.sam_propagation_generation.get_value() != generation {
                            return;
                        }
                        if let Ok(preview) = get_bytes(&sam_propagation_slice_url(
                            &origin,
                            &dataset,
                            &current.id,
                            z,
                        ))
                        .await
                        .and_then(|bytes| decode_sam_preview_binary(&bytes))
                        {
                            if let Some(mask) = preview
                                .candidates
                                .iter()
                                .find(|candidate| candidate.candidate == preview.selected_candidate)
                                .and_then(|candidate| candidate.mask.clone())
                            {
                                self.sam_propagation_masks.update(|masks| {
                                    masks.retain(|(_, loaded, _)| *loaded != z);
                                    masks.push((status.revision, z, mask));
                                    masks.sort_unstable_by_key(|(_, z, _)| *z);
                                });
                            }
                            if z == current_z {
                                self.sam_preview.set(Some(preview));
                                self.sam_propagation_preview_z.set(Some(z));
                            }
                        }
                    }
                    self.sam_inference.set(false);
                    self.status.set("SAM z correction ready".into());
                }
                Err(message) => {
                    self.sam_inference.set(false);
                    self.fail(message);
                }
            }
        });
    }

    fn cancel_sam_propagation(self) {
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            self.sam_propagation.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        self.sam_propagation_generation
            .update_value(|value| *value = value.wrapping_add(1));
        spawn_local(async move {
            match delete_json::<SamPropagationStatus>(&sam_propagation_url(
                &origin,
                &dataset,
                &current.id,
            ))
            .await
            {
                Ok(status) => {
                    self.sam_propagation.set(Some(status));
                    self.sam_propagation_masks.set(Vec::new());
                    self.sam_inference.set(false);
                    self.status.set("SAM z propagation cancelled".into());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn commit_sam_propagation(self) {
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            self.sam_propagation.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let request = SamPropagationCommitRequest {
            expected_revision: current.revision,
            result_name: self.sam_result_name.get_untracked(),
            label_id: self.sam_label_id.get_untracked(),
        };
        self.sam_inference.set(true);
        self.status.set("Publishing propagated SAM volume…".into());
        spawn_local(async move {
            match post_json::<SamAcceptResponse, _>(
                &sam_propagation_commit_url(&origin, &dataset, &current.id),
                &request,
            )
            .await
            {
                Ok(result) => {
                    self.sam_inference.set(false);
                    self.sam_propagation.set(None);
                    self.sam_propagation_preview_z.set(None);
                    self.sam_propagation_masks.set(Vec::new());
                    self.sam_preview.set(None);
                    self.clear_sam_prompts();
                    self.status.set(format!(
                        "Published {} as a 3D object ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) => {
                    self.sam_inference.set(false);
                    self.fail(message);
                }
            }
        });
    }

    fn accept_sam_preview(self) {
        let (Some(dataset), Some(preview)) = (
            self.dataset.get_untracked(),
            self.sam_preview.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let prompts = self.sam_prompts.get_untracked();
        let prompt_revision = prompts.revision;
        let candidate = self.sam_candidate.get_untracked();
        let result_name = self.sam_result_name.get_untracked();
        let mode = self.sam_accept_mode.get_untracked();
        let label_id =
            (mode != SamAcceptMode::NewResult).then(|| self.sam_label_id.get_untracked());
        let schema = self.sam_label_schema.get_untracked();
        let annotation_class = schema
            .classes
            .iter()
            .find(|class| class.class_id == self.sam_active_class_id.get_untracked())
            .cloned();
        let schema_revision_id = annotation_class
            .as_ref()
            .map(|_| schema.revision_id.clone());
        self.sam_inference.set(true);
        self.status.set("Publishing SAM label…".into());
        spawn_local(async move {
            let prompts = match self.sam_wire_prompts(&origin, &dataset, prompts).await {
                Ok(prompts) => prompts,
                Err(message) => {
                    if prompt_revision == self.sam_prompts.get_untracked().revision {
                        self.sam_inference.set(false);
                        self.fail(message);
                    }
                    return;
                }
            };
            let request = SamAcceptRequest {
                preview: SamPreviewRequest {
                    prompts,
                    plane: self
                        .sam_work_area
                        .get_untracked()
                        .map(|area| area.plane)
                        .unwrap_or_default(),
                    image_recipe_revision: preview.image_recipe_revision,
                    model_revision_id: self.sam_model_revision_id.get_untracked(),
                    work_area_id: self.sam_work_area.get_untracked().map(|area| area.id),
                },
                candidate,
                result_name,
                corrections: self.sam_corrections.get_untracked(),
                annotation_class,
                label_schema_revision_id: schema_revision_id,
                mode,
                label_id,
            };
            match post_json::<SamAcceptResponse, _>(&sam_accept_url(&origin, &dataset), &request)
                .await
            {
                Ok(result) => {
                    self.sam_inference.set(false);
                    self.sam_preview.set(None);
                    self.sam_corrections.set(Vec::new());
                    self.sam_correction_redo.set(Vec::new());
                    self.clear_sam_prompts();
                    self.status.set(format!(
                        "Published {} ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) => {
                    self.sam_inference.set(false);
                    self.fail(message);
                }
            }
        });
    }

    fn refresh_layers(self) {
        let Some(dataset) = self.dataset.get() else {
            return;
        };
        let url = dataset_image_url(&self.origin.get(), &dataset);
        spawn_local(async move {
            match get_json::<DatasetImageDescriptor>(&url).await {
                Ok(descriptor) => {
                    if self.dataset.get_untracked().as_ref() != Some(&dataset) {
                        return;
                    }
                    let layers = descriptor.layers.clone();
                    self.source_revision.set(descriptor.source_revision.clone());
                    self.voxel_shape.set(Some(descriptor.voxel_shape_xyz));
                    self.voxel_spacing.set(descriptor.voxel_spacing_xyz);
                    self.spatial_units.set(descriptor.spatial_units_xyz.clone());
                    self.pyramid_shapes_xyz
                        .set(descriptor.pyramid_shapes_xyz.clone());
                    self.timepoint_count.set(descriptor.timepoint_count.max(1));
                    self.cache_image_descriptor(descriptor);
                    self.slice_windows.set(
                        layers
                            .iter()
                            .flat_map(|layer| {
                                layer.channels.iter().map(move |channel| {
                                    (
                                        (layer.layer_id, channel.source_index),
                                        [channel.window_start, channel.window_end],
                                    )
                                })
                            })
                            .collect(),
                    );
                    let channel_colors = layers
                        .iter()
                        .flat_map(|layer| layer.channels.iter())
                        .map(|channel| channel.color_srgb)
                        .collect::<Vec<_>>();
                    self.layers.set(layers);
                    self.apply_pending_image_view(&dataset);

                    // Feature and channel metadata are fetched concurrently. If features won the
                    // race, repeat their automatic assignment now that channel colours are known.
                    let object_names = self
                        .object_layers
                        .get_untracked()
                        .into_iter()
                        .map(|layer| layer.summary.name)
                        .collect::<Vec<_>>();
                    let object_colors = assign_distinct_colors(
                        object_names.iter().map(String::as_str),
                        channel_colors.iter().copied(),
                    );
                    self.object_layers.update(|objects| {
                        for object in objects {
                            object.color = object_colors[&object.summary.name];
                        }
                    });

                    let annotation_layers = self.annotation_layers.get_untracked();
                    let annotation_keys = annotation_layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let annotation_colors = assign_distinct_colors(
                        annotation_keys.iter().map(String::as_str),
                        channel_colors
                            .into_iter()
                            .chain(object_colors.values().copied()),
                    );
                    self.annotation_styles.update_value(|styles| {
                        for (layer, key) in annotation_layers.iter().zip(&annotation_keys) {
                            styles.entry(layer.id).or_default().class_color =
                                annotation_colors[key];
                        }
                    });
                    if let Some(id) = self.annotation_layer.get_untracked() {
                        if let Some(style) = self.annotation_styles.get_value().get(&id) {
                            self.annotation_class_color.set(style.class_color);
                        }
                    }
                    self.try_apply_pending_shared_view();
                    self.finish_pending_tab_refresh(&dataset);
                    self.try_apply_pending_tab_snapshot();
                }
                Err(message) => {
                    if self.dataset.get_untracked().as_ref() == Some(&dataset) {
                        self.finish_pending_tab_refresh(&dataset);
                        self.try_apply_pending_tab_snapshot();
                        self.fail(message);
                    }
                }
            }
        });
    }

    fn sam_image_recipe(self) -> SamWorkAreaImageRecipe {
        let windows = self.slice_windows.get_untracked();
        SamWorkAreaImageRecipe {
            revision: self.tile_generation.get_untracked(),
            channels: self
                .layers
                .get_untracked()
                .into_iter()
                .flat_map(|layer| {
                    let visible = layer.visible;
                    let windows = &windows;
                    layer
                        .channels
                        .into_iter()
                        .map(move |channel| SamWorkAreaChannel {
                            layer_id: layer.layer_id,
                            source_index: channel.source_index,
                            enabled: visible && channel.enabled,
                            color_srgb: channel.color_srgb,
                            window: windows
                                .get(&(layer.layer_id, channel.source_index))
                                .copied()
                                .unwrap_or([channel.window_start, channel.window_end]),
                            opacity: channel.opacity,
                            inverted: channel.inverted,
                        })
                })
                .collect(),
        }
    }

    fn refresh_sam_work_areas(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let generation = self.sam_work_areas_generation.get_value().wrapping_add(1);
        self.sam_work_areas_generation.set_value(generation);
        spawn_local(async move {
            match get_json::<Vec<SamWorkArea>>(&sam_work_areas_url(&origin, &dataset)).await {
                Ok(areas)
                    if self.dataset.get_untracked().as_ref() == Some(&dataset)
                        && self.sam_work_areas_generation.get_value() == generation =>
                {
                    let sole_area = (areas.len() == 1).then(|| areas[0].id.clone());
                    self.sam_work_areas.set(areas);
                    // A persisted work area being visible in the sidebar while every prompt tool
                    // is disabled looks like a broken editor. With no choice to resolve, make the
                    // sole area active immediately. Multiple areas still require an explicit
                    // selection because changing the active plane/focus is consequential.
                    if self.sam_work_area.get_untracked().is_none() {
                        if let Some(id) = sole_area {
                            self.select_sam_work_area(Some(id));
                        }
                    }
                }
                Ok(_) => {}
                Err(message) => self.fail(message),
            }
        });
    }

    fn refresh_annotation_snapshots(self, dataset: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<Vec<AnnotationSnapshotSummary>>(&annotation_snapshots_url(
                &origin, &dataset,
            ))
            .await
            {
                Ok(snapshots) => self.annotation_snapshots.set(snapshots),
                Err(message) => self.fail(message),
            }
        });
    }

    fn current_scientific_scene(self) -> SceneSnapshot {
        let dataset = self.dataset.get_untracked().unwrap_or_default();
        let image_layers = self.layers.get_untracked();
        let channel_windows = self.slice_windows.get_untracked();
        let volume_exclusions = self.volume_channel_exclusions.get_untracked();
        let channels = image_layers
            .iter()
            .enumerate()
            .flat_map(|(index, layer)| {
                let source = if index == 0 {
                    dataset.clone()
                } else {
                    layer.name.clone()
                };
                let mut name_counts = HashMap::<String, usize>::new();
                for name in layer
                    .channels
                    .iter()
                    .filter_map(|channel| channel.label.as_ref())
                    .filter(|name| !name.trim().is_empty())
                {
                    *name_counts.entry(name.clone()).or_default() += 1;
                }
                let channel_windows = &channel_windows;
                let volume_exclusions = &volume_exclusions;
                layer.channels.iter().map(move |channel| {
                    let window = channel_windows
                        .get(&(layer.layer_id, channel.source_index))
                        .copied()
                        .unwrap_or([channel.window_start, channel.window_end]);
                    MovieChannelState {
                        dataset_id: source.clone(),
                        layer_key: format!("image:{source}"),
                        channel_name: channel.label.clone().filter(|value| {
                            !value.trim().is_empty() && name_counts.get(value) == Some(&1)
                        }),
                        source_index_fallback: channel.source_index,
                        enabled: layer.visible && channel.enabled,
                        volume_enabled: !volume_exclusions
                            .contains(&(layer.layer_id, channel.source_index)),
                        color: channel.color_srgb.map(|value| f32::from(value) / 255.0),
                        window: [window[0] as f32, window[1] as f32],
                        opacity: channel.opacity,
                        inverted: channel.inverted,
                        rendering_mode: "composite".into(),
                    }
                })
            })
            .collect();
        let mut layers = image_layers
            .iter()
            .enumerate()
            .map(|(index, layer)| MovieLayerState {
                stable_key: format!(
                    "image:{}",
                    if index == 0 {
                        dataset.as_str()
                    } else {
                        layer.name.as_str()
                    }
                ),
                kind: MovieLayerKind::Image,
                source_dataset: Some(if index == 0 {
                    dataset.clone()
                } else {
                    layer.name.clone()
                }),
                source_revision: None,
                visible: layer.visible,
                opacity: 1.0,
                style_revision: None,
                filter_revision: None,
            })
            .collect::<Vec<_>>();
        layers.extend(
            self.label_layers
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("label:{}", layer.summary.name),
                    kind: MovieLayerKind::Label,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: layer.opacity as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        layers.extend(
            self.object_layers
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("object:{}", layer.summary.name),
                    kind: MovieLayerKind::Object,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: layer.opacity as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        layers.extend(
            self.annotation_layers
                .get_untracked()
                .iter()
                .map(|layer| MovieLayerState {
                    stable_key: format!("annotation:{}", layer.id),
                    kind: MovieLayerKind::Annotation,
                    source_dataset: None,
                    source_revision: None,
                    visible: layer.visible,
                    opacity: self.annotation_opacity.get_untracked() as f32,
                    style_revision: None,
                    filter_revision: None,
                }),
        );
        let camera = self.camera.get_untracked();
        let label_styles = self
            .label_layers
            .get_untracked()
            .into_iter()
            .map(|layer| MovieLabelState {
                stable_key: format!("label:{}", layer.summary.name),
                color_domain: layer
                    .color_domain
                    .as_ref()
                    .map(|value| value.as_str().to_owned()),
                outline: layer.outline,
                hover_outline: layer.hover_outline,
                show_fragments: layer.show_fragments,
                isolate: layer.isolate,
                toggled_only: layer.toggled_only,
                selected_ids: layer.selections().map(|value| value.id).collect(),
                selected_3d_mode: if !layer.highlight_selected_3d {
                    MovieSelectedLabel3dMode::None
                } else if !layer.selected_surface_only {
                    MovieSelectedLabel3dMode::Filled
                } else if layer.selected_surface_excludes_volume_boundary {
                    MovieSelectedLabel3dMode::SurfaceInner
                } else {
                    MovieSelectedLabel3dMode::SurfaceEdge
                },
                all_3d_mode: if !layer.show_all_3d {
                    MovieSelectedLabel3dMode::None
                } else if !layer.all_3d_surface_only {
                    MovieSelectedLabel3dMode::Filled
                } else if layer.all_3d_excludes_volume_boundary {
                    MovieSelectedLabel3dMode::SurfaceInner
                } else {
                    MovieSelectedLabel3dMode::SurfaceEdge
                },
                selected_3d_color: layer.selected_3d_color,
                shade_selected_3d: layer.shade_selected_3d,
                shade_all_3d: layer.shade_all_3d,
            })
            .collect();
        SceneSnapshot {
            camera: MovieCamera {
                orientation: camera.orientation,
                focus_xyz: self.focus.get_untracked(),
                zoom: camera.zoom,
                projection: MovieProjection::Orthographic,
            },
            timepoint: self.timepoint.get_untracked(),
            channels,
            layers,
            label_styles,
            object_overlays: self.object_overlay_requests(),
            slices_xyz: self.focus.get_untracked(),
            depth_scale: self.depth_scale.get_untracked(),
            overlays: MovieOverlayState {
                scale_bar: false,
                scale_unit: self
                    .spatial_units
                    .get_untracked()
                    .into_iter()
                    .flatten()
                    .next(),
                timestamp: false,
                title: None,
            },
        }
    }

    fn apply_movie_scene(self, scene: SceneSnapshot) {
        self.apply_scientific_scene(scene, true);
    }

    fn apply_scientific_scene(self, scene: SceneSnapshot, movie_preview: bool) {
        if movie_preview && self.renderer.get_untracked() == Renderer::Browser {
            self.renderer.set(Renderer::Server);
            self.notice.set(Some(
                "Movie preview uses the deterministic server renderer".into(),
            ));
        }
        if movie_preview {
            self.movie_frame_scene.set(Some(scene.clone()));
        }
        self.camera.set(Camera {
            orientation: scene.camera.orientation,
            zoom: scene.camera.zoom,
        });
        self.focus.set(scene.camera.focus_xyz);
        self.crosshair.set(
            scene
                .camera
                .focus_xyz
                .map(|value| value.max(0.0).floor() as u32),
        );
        self.depth_scale.set(scene.depth_scale);
        self.timepoint.set(
            scene
                .timepoint
                .min(self.timepoint_count.get_untracked().saturating_sub(1)),
        );
        let primary_dataset = self.dataset.get_untracked().unwrap_or_default();
        self.layers.update(|layers| {
            for (layer_index, layer) in layers.iter_mut().enumerate() {
                let source = if layer_index == 0 {
                    primary_dataset.as_str()
                } else {
                    layer.name.as_str()
                };
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == format!("image:{source}"))
                {
                    layer.visible = state.visible;
                }
                for channel in &mut layer.channels {
                    if let Some(state) = scene.channels.iter().find(|state| {
                        state.dataset_id == source
                            && state.layer_key == format!("image:{source}")
                            && match (&state.channel_name, &channel.label) {
                                (Some(left), Some(right)) => left == right,
                                _ => state.source_index_fallback == channel.source_index,
                            }
                    }) {
                        channel.enabled = state.enabled;
                        channel.color_srgb = state
                            .color
                            .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8);
                        channel.window_start = f64::from(state.window[0]);
                        channel.window_end = f64::from(state.window[1]);
                        channel.opacity = state.opacity;
                        channel.inverted = state.inverted;
                    }
                }
            }
        });
        let mut exclusions = HashSet::new();
        let mut applied_windows = Vec::new();
        for (layer_index, layer) in self.layers.get_untracked().iter().enumerate() {
            let source = if layer_index == 0 {
                primary_dataset.as_str()
            } else {
                layer.name.as_str()
            };
            for channel in &layer.channels {
                if let Some(state) = scene.channels.iter().find(|state| {
                    state.dataset_id == source
                        && state.layer_key == format!("image:{source}")
                        && match (&state.channel_name, &channel.label) {
                            (Some(left), Some(right)) => left == right,
                            _ => state.source_index_fallback == channel.source_index,
                        }
                }) {
                    applied_windows.push((
                        (layer.layer_id, channel.source_index),
                        [f64::from(state.window[0]), f64::from(state.window[1])],
                    ));
                    if !state.volume_enabled {
                        exclusions.insert((layer.layer_id, channel.source_index));
                    }
                }
            }
        }
        self.slice_windows.update(|windows| {
            for (key, window) in applied_windows {
                windows.insert(key, window);
            }
        });
        self.volume_channel_exclusions.set(exclusions);
        self.label_layers.update(|layers| {
            for layer in layers {
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == format!("label:{}", layer.summary.name))
                {
                    layer.visible = state.visible;
                    layer.opacity = f64::from(state.opacity);
                }
                if let Some(style) = scene
                    .label_styles
                    .iter()
                    .find(|style| style.stable_key == format!("label:{}", layer.summary.name))
                {
                    layer.color_domain = style
                        .color_domain
                        .as_deref()
                        .and_then(|value| ngff_label_map::DomainId::new(value.to_owned()).ok());
                    layer.outline = style.outline;
                    layer.hover_outline = style.hover_outline;
                    layer.show_fragments = style.show_fragments;
                    layer.isolate = style.isolate;
                    layer.toggled_only = style.toggled_only;
                    let mut selected = style
                        .selected_ids
                        .iter()
                        .copied()
                        .map(|id| LabelInspection {
                            id,
                            name: None,
                            acronym: None,
                            fragment: None,
                            segment_map_revision: None,
                            stored_entity: None,
                            display_entity: None,
                            related_entities: Default::default(),
                        })
                        .collect::<Vec<_>>();
                    layer.selected = selected.pop();
                    layer.additional_selected = selected;
                    layer.highlight_selected_3d =
                        style.selected_3d_mode != MovieSelectedLabel3dMode::None;
                    layer.selected_surface_only = matches!(
                        style.selected_3d_mode,
                        MovieSelectedLabel3dMode::SurfaceEdge
                            | MovieSelectedLabel3dMode::SurfaceInner
                    );
                    layer.selected_surface_excludes_volume_boundary =
                        style.selected_3d_mode == MovieSelectedLabel3dMode::SurfaceInner;
                    layer.show_all_3d = style.all_3d_mode != MovieSelectedLabel3dMode::None;
                    layer.all_3d_surface_only = matches!(
                        style.all_3d_mode,
                        MovieSelectedLabel3dMode::SurfaceEdge
                            | MovieSelectedLabel3dMode::SurfaceInner
                    );
                    layer.all_3d_excludes_volume_boundary =
                        style.all_3d_mode == MovieSelectedLabel3dMode::SurfaceInner;
                    layer.selected_3d_color = style.selected_3d_color;
                    layer.shade_selected_3d = style.shade_selected_3d;
                    layer.shade_all_3d = style.shade_all_3d;
                }
            }
        });
        self.object_layers.update(|layers| {
            for layer in layers {
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == format!("object:{}", layer.summary.name))
                {
                    layer.visible = state.visible;
                    layer.opacity = f64::from(state.opacity);
                }
                if let Some(overlay) = scene
                    .object_overlays
                    .iter()
                    .find(|overlay| overlay.name == layer.summary.name)
                {
                    layer.color = overlay.color;
                    layer.opacity = f64::from(overlay.opacity);
                    layer.size_by = overlay.size_by;
                    layer.color_by = overlay.color_by;
                    layer.categorical = overlay.categorical;
                    layer.display_mode = if overlay.toggled_only {
                        ObjectDisplayMode::Toggled
                    } else {
                        ObjectDisplayMode::All
                    };
                    if let Some(radius) = overlay.radius_pixels {
                        layer.size =
                            f64::from(radius) * 2.0 / window().device_pixel_ratio().max(0.5);
                    }
                    layer.filters.fill(None);
                    if let Some(gate) = overlay
                        .gate
                        .as_deref()
                        .and_then(|value| serde_json::from_str::<GateDefinition>(value).ok())
                    {
                        for clause in gate.all {
                            if let GateClause::Range { range } = clause {
                                if let Some(index) = layer
                                    .summary
                                    .columns
                                    .iter()
                                    .position(|column| column.name == range.column)
                                {
                                    layer.filters[index] = Some([range.min, range.max]);
                                }
                            }
                        }
                    }
                }
            }
        });
        self.annotation_layers.update(|layers| {
            for layer in layers {
                if let Some(state) = scene
                    .layers
                    .iter()
                    .find(|state| state.stable_key == format!("annotation:{}", layer.id))
                {
                    layer.visible = state.visible;
                }
            }
        });
        self.feature_generation
            .update(|value| *value = value.wrapping_add(1));
        self.tile_generation
            .update(|value| *value = value.wrapping_add(1));
        self.request_orthogonal();
        self.request_volume();
    }

    fn frame_movie_scene(self) -> Option<SceneSnapshot> {
        self.movie.get_untracked()?;
        if self.movie_playing.get_untracked() {
            return self.movie_frame_scene.get_untracked();
        }
        let mut current = self.current_scientific_scene();
        if let Some(evaluated) = self.movie_frame_scene.get_untracked() {
            current.overlays = evaluated.overlays;
        }
        Some(current)
    }

    /// A volume-only display override. Hiding intensity must not mutate image layer visibility,
    /// because those same layers still feed the linked 2D panes.
    fn frame_volume_scene(self) -> Option<SceneSnapshot> {
        let visible = self.image_volume_visible.get_untracked();
        // A volume request always carries its complete display recipe. This keeps per-client LUT
        // and 3D inclusion state attached to the frame instead of depending on mutable server
        // session state shared with slice requests or other clients.
        let mut scene = self
            .frame_movie_scene()
            .unwrap_or_else(|| self.current_scientific_scene());
        if !visible {
            for layer in &mut scene.layers {
                if layer.kind == MovieLayerKind::Image {
                    layer.visible = false;
                }
            }
            for channel in &mut scene.channels {
                channel.enabled = false;
            }
        }
        Some(scene)
    }

    fn refresh_movies(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match get_json::<Vec<MovieProjectSummary>>(&movies_url(&origin, &dataset)).await {
                Ok(movies) if self.dataset.get_untracked().as_ref() == Some(&dataset) => {
                    self.movies.set(movies)
                }
                Ok(_) => {}
                Err(message) => self.fail(message),
            }
        });
    }

    fn current_viewer_snapshot(self) -> ViewerSnapshot {
        let analysis = if let Some(profile) = self.line_profile.get_untracked() {
            Some(AnalysisView::LineProfile {
                plane: profile.plane,
                line: profile.line,
                level: profile.level,
                normalize: self.profile_normalize.get_untracked(),
            })
        } else {
            self.gate_editor
                .get_untracked()
                .map(|editor| AnalysisView::Gate {
                    object_table: editor.object_name,
                    plot: match editor.kind {
                        GatePlotKind::Histogram => SavedGatePlot::Histogram,
                        GatePlotKind::Scatter => SavedGatePlot::Scatter,
                    },
                    x: editor.x,
                    y: editor.y,
                    color: editor.color,
                    gate: save_gate(&editor.gate),
                })
        };
        ViewerSnapshot {
            schema_version: VIEWER_SNAPSHOT_VERSION,
            scene: self.current_scientific_scene(),
            workspace: WorkspaceView {
                pane_preset: save_pane_preset(
                    self.pane_preset.get_untracked(),
                    self.view_mode.get_untracked(),
                ),
                zoom_2d: {
                    let zoom = self.zoom_2d.get_untracked();
                    [zoom.xy, zoom.xz, zoom.yz]
                },
                analysis_split_ratio: self.analysis_split_ratio.get_untracked(),
                grid_split_ratio: self.grid_split_ratio.get_untracked(),
                centered_2d_zoom: self.centered_2d_zoom.get_untracked(),
                image_volume_visible: self.image_volume_visible.get_untracked(),
            },
            slice_channel_windows: {
                let windows = self.slice_windows.get_untracked();
                let primary = self.dataset.get_untracked().unwrap_or_default();
                self.layers
                    .get_untracked()
                    .iter()
                    .enumerate()
                    .flat_map(|(index, layer)| {
                        let dataset_id = if index == 0 {
                            primary.clone()
                        } else {
                            layer.name.clone()
                        };
                        let layer_key = format!("image:{dataset_id}");
                        let windows = &windows;
                        layer.channels.iter().filter_map(move |channel| {
                            windows
                                .get(&(layer.layer_id, channel.source_index))
                                .map(|window| SavedChannelWindow {
                                    dataset_id: dataset_id.clone(),
                                    layer_key: layer_key.clone(),
                                    channel_name: channel
                                        .label
                                        .clone()
                                        .filter(|value| !value.trim().is_empty()),
                                    source_index_fallback: channel.source_index,
                                    window: *window,
                                })
                        })
                    })
                    .collect()
            },
            analysis,
        }
    }

    fn apply_viewer_snapshot(self, snapshot: ViewerSnapshot) {
        let available_channels = self
            .layers
            .get_untracked()
            .iter()
            .map(|layer| layer.channels.len())
            .sum::<usize>();
        let applied_channels = snapshot
            .scene
            .channels
            .iter()
            .filter(|saved| {
                self.layers
                    .get_untracked()
                    .iter()
                    .enumerate()
                    .any(|(index, layer)| {
                        let source = if index == 0 {
                            self.dataset.get_untracked().unwrap_or_default()
                        } else {
                            layer.name.clone()
                        };
                        source == saved.dataset_id
                            && layer.channels.iter().any(|channel| {
                                match (&saved.channel_name, &channel.label) {
                                    (Some(left), Some(right)) => left == right,
                                    _ => saved.source_index_fallback == channel.source_index,
                                }
                            })
                    })
            })
            .count();
        let mut warnings = Vec::new();
        if applied_channels < snapshot.scene.channels.len() {
            warnings.push(format!(
                "{} saved channel(s) are no longer present",
                snapshot.scene.channels.len() - applied_channels
            ));
        }
        if available_channels == 0 {
            warnings.push("dataset channel metadata is unavailable".into());
        }
        self.zoom_2d.set(PerPlane {
            xy: snapshot.workspace.zoom_2d[0],
            xz: snapshot.workspace.zoom_2d[1],
            yz: snapshot.workspace.zoom_2d[2],
        });
        self.analysis_split_ratio
            .set(snapshot.workspace.analysis_split_ratio.clamp(0.2, 0.8));
        self.grid_split_ratio.set(
            snapshot
                .workspace
                .grid_split_ratio
                .map(|v| v.clamp(0.2, 0.8)),
        );
        self.centered_2d_zoom
            .set(snapshot.workspace.centered_2d_zoom);
        self.image_volume_visible
            .set(snapshot.workspace.image_volume_visible);
        let primary = self.dataset.get_untracked().unwrap_or_default();
        let saved_windows = snapshot.slice_channel_windows.clone();
        self.slice_windows.update(|windows| {
            for (index, layer) in self.layers.get_untracked().iter().enumerate() {
                let dataset_id = if index == 0 {
                    primary.as_str()
                } else {
                    layer.name.as_str()
                };
                for channel in &layer.channels {
                    if let Some(saved) = saved_windows.iter().find(|saved| {
                        saved.dataset_id == dataset_id
                            && match (&saved.channel_name, &channel.label) {
                                (Some(left), Some(right)) => left == right,
                                _ => saved.source_index_fallback == channel.source_index,
                            }
                    }) {
                        windows.insert((layer.layer_id, channel.source_index), saved.window);
                    }
                }
            }
        });
        apply_saved_pane(self, snapshot.workspace.pane_preset);
        self.apply_scientific_scene(snapshot.scene, false);
        match snapshot.analysis {
            Some(AnalysisView::LineProfile {
                plane,
                line,
                level,
                normalize,
            }) => {
                self.profile_normalize.set(normalize);
                self.request_line_profile(plane, line, level);
            }
            Some(AnalysisView::Gate {
                object_table,
                plot,
                x,
                y,
                color,
                gate,
            }) => {
                if self
                    .object_layers
                    .get_untracked()
                    .iter()
                    .any(|layer| layer.summary.name == object_table)
                {
                    self.gate_editor.set(Some(GateEditorState {
                        object_name: object_table,
                        kind: match plot {
                            SavedGatePlot::Histogram => GatePlotKind::Histogram,
                            SavedGatePlot::Scatter => GatePlotKind::Scatter,
                        },
                        x,
                        y,
                        color,
                        lut: MeasurementLut::default(),
                        gate: load_gate(gate),
                        response: None,
                        loading: true,
                        error: None,
                    }));
                    self.request_gate_plot();
                } else {
                    warnings.push("saved gate object table is no longer present".into());
                }
            }
            None => {}
        }
        self.relayout();
        let suffix = if warnings.is_empty() {
            String::new()
        } else {
            format!("; {}", warnings.join("; "))
        };
        self.status.set(format!(
            "Applied shared view ({applied_channels} channel settings){suffix}"
        ));
    }

    fn try_apply_pending_shared_view(self) {
        if self.feature_loading.get_untracked() || self.layers.get_untracked().is_empty() {
            return;
        }
        let Some(shared) = self.pending_shared_view.get_value() else {
            return;
        };
        if self.dataset.get_untracked().as_deref() != Some(shared.dataset_id.as_str()) {
            return;
        }
        self.pending_shared_view.set_value(None);
        self.apply_viewer_snapshot(shared.snapshot);
    }

    fn finish_pending_tab_refresh(self, dataset: &str) {
        self.pending_tab_snapshot.update_value(|pending| {
            if let Some((wanted, _, remaining)) = pending.as_mut() {
                if wanted == dataset {
                    *remaining = remaining.saturating_sub(1);
                }
            }
        });
    }

    fn try_apply_pending_tab_snapshot(self) {
        if self.feature_loading.get_untracked() || self.layers.get_untracked().is_empty() {
            return;
        }
        let Some((dataset, snapshot, remaining)) = self.pending_tab_snapshot.get_value() else {
            return;
        };
        if remaining != 0 || self.dataset.get_untracked().as_deref() != Some(dataset.as_str()) {
            return;
        }
        self.pending_tab_snapshot.set_value(None);
        self.apply_viewer_snapshot(snapshot);
        self.status
            .set(format!("Restored cached view for {dataset}"));
    }

    fn refresh_bookmarks(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            let bookmarks =
                get_json::<Vec<BookmarkSummary>>(&bookmarks_url(&origin, &dataset)).await;
            let shares =
                get_json::<Vec<SharedViewSummary>>(&shared_views_url(&origin, &dataset)).await;
            if self.dataset.get_untracked().as_ref() != Some(&dataset) {
                return;
            }
            match (bookmarks, shares) {
                (Ok(bookmarks), Ok(shares)) => {
                    self.bookmarks.set(bookmarks);
                    self.shared_views.set(shares);
                }
                (Err(message), _) | (_, Err(message)) => self.fail(message),
            }
        });
    }

    fn create_bookmark(self, name: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let request = BookmarkCreate {
            name,
            snapshot: self.current_viewer_snapshot(),
        };
        spawn_local(async move {
            match post_json::<Bookmark, _>(&bookmarks_url(&origin, &dataset), &request).await {
                Ok(value) => {
                    self.active_bookmark.set(Some(value));
                    self.refresh_bookmarks();
                    self.status.set("View bookmarked".into());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn open_bookmark(self, id: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match get_json::<Bookmark>(&bookmark_url(&origin, &dataset, &id)).await {
                Ok(value) => {
                    self.apply_viewer_snapshot(value.snapshot.clone());
                    self.active_bookmark.set(Some(value));
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn update_bookmark_from_current(self, id: String) {
        let (Some(dataset), Some(current), origin) = (
            self.dataset.get_untracked(),
            self.active_bookmark.get_untracked().filter(|v| v.id == id),
            self.origin.get_untracked(),
        ) else {
            return;
        };
        let request = BookmarkUpdate {
            expected_revision: current.revision,
            name: current.name,
            snapshot: self.current_viewer_snapshot(),
        };
        spawn_local(async move {
            match put_json::<Bookmark, _>(&bookmark_url(&origin, &dataset, &id), &request).await {
                Ok(value) => {
                    self.active_bookmark.set(Some(value));
                    self.refresh_bookmarks();
                    self.status.set("Bookmark updated".into());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn delete_bookmark(self, id: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match delete_request(&bookmark_url(&origin, &dataset, &id)).await {
                Ok(()) => {
                    if self
                        .active_bookmark
                        .get_untracked()
                        .is_some_and(|v| v.id == id)
                    {
                        self.active_bookmark.set(None);
                    }
                    self.refresh_bookmarks();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn share_bookmark(self, id: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match post_json::<ShareLink, _>(&bookmark_share_url(&origin, &dataset, &id), &()).await
            {
                Ok(link) => {
                    show_share_link(&link.relative_url);
                    self.refresh_bookmarks();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn share_current_view(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let request = ShareCurrentView {
            snapshot: self.current_viewer_snapshot(),
        };
        spawn_local(async move {
            match post_json::<ShareLink, _>(&shared_views_url(&origin, &dataset), &request).await {
                Ok(link) => {
                    show_share_link(&link.relative_url);
                    self.refresh_bookmarks();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn revoke_shared_view(self, token: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match delete_request(&shared_view_url(&origin, &token)).await {
                Ok(()) => {
                    self.refresh_bookmarks();
                    self.status.set("Shared link revoked".into());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn create_movie(self, name: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let request = MovieProjectCreate {
            name,
            duration_seconds: 4.0,
            initial_scene: self.current_scientific_scene(),
            default_render: MovieRenderSettings::default(),
        };
        spawn_local(async move {
            match post_json::<MovieProject, _>(&movies_url(&origin, &dataset), &request).await {
                Ok(project) => {
                    self.movie.set(Some(project.clone()));
                    if let Ok(scene) = project.evaluate(0.0) {
                        self.apply_movie_scene(scene);
                    }
                    self.movie_time.set(0.0);
                    self.refresh_movies();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn open_movie(self, id: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match get_json::<MovieProject>(&movie_url(&origin, &dataset, &id)).await {
                Ok(project) => {
                    self.movie_time.set(0.0);
                    self.movie.set(Some(project.clone()));
                    if let Ok(scene) = project.evaluate(0.0) {
                        self.apply_movie_scene(scene);
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn save_movie(self, project: MovieProject) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let id = project.id.clone();
        let request = MovieProjectUpdate {
            expected_revision: project.revision,
            name: project.name,
            duration_seconds: project.duration_seconds,
            scene_keyframes: project.scene_keyframes,
            tracks: project.tracks,
            default_render: project.default_render,
        };
        spawn_local(async move {
            match put_json::<MovieProject, _>(&movie_url(&origin, &dataset, &id), &request).await {
                Ok(project) => {
                    self.movie.set(Some(project));
                    self.refresh_movies();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn add_movie_keyframe(self) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let overlays = project
            .scene_keyframes
            .first()
            .map(|keyframe| keyframe.scene.overlays.clone())
            .unwrap_or_default();
        let at_seconds = if project.scene_keyframes.len() == 1 {
            project.duration_seconds
        } else {
            project.duration_seconds += 2.0;
            project.duration_seconds
        };
        let mut scene = self.current_scientific_scene();
        scene.overlays = overlays;
        project.scene_keyframes.push(MovieSceneKeyframe {
            id: format!(
                "kf-{}-{}",
                js_sys::Date::now() as u64,
                project.scene_keyframes.len()
            ),
            at_seconds,
            easing_to_next: MovieEasing::Smooth,
            scene,
        });
        self.save_movie(project);
    }

    fn apply_movie_template(self, template: &str) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let base = self.current_scientific_scene();
        let (duration, scenes) = match template {
            "turntable" => {
                let scenes = (0..=4)
                    .map(|step| {
                        let angle = step as f32 * std::f32::consts::FRAC_PI_2;
                        let rotation = [0.0, (angle * 0.5).sin(), 0.0, (angle * 0.5).cos()];
                        let mut scene = base.clone();
                        scene.camera.orientation =
                            quaternion_product(rotation, base.camera.orientation);
                        scene
                    })
                    .collect::<Vec<_>>();
                (8.0, scenes)
            }
            "rock" => {
                let scenes = [-20.0_f32, 20.0, -20.0]
                    .into_iter()
                    .map(|degrees| {
                        let angle = degrees.to_radians();
                        let rotation = [0.0, (angle * 0.5).sin(), 0.0, (angle * 0.5).cos()];
                        let mut scene = base.clone();
                        scene.camera.orientation =
                            quaternion_product(rotation, base.camera.orientation);
                        scene
                    })
                    .collect();
                (4.0, scenes)
            }
            "views" => {
                let Some(first) = project.scene_keyframes.first() else {
                    return;
                };
                let Some(last) = project.scene_keyframes.last() else {
                    return;
                };
                (4.0, vec![first.scene.clone(), last.scene.clone()])
            }
            "time" => {
                let mut end = base.clone();
                end.timepoint = self.timepoint_count.get_untracked().saturating_sub(1);
                (6.0, vec![base, end])
            }
            "z-slice" => {
                let mut start = base.clone();
                let mut end = base.clone();
                start.slices_xyz[2] = 0.0;
                start.camera.focus_xyz[2] = 0.0;
                end.slices_xyz[2] = self
                    .voxel_shape
                    .get_untracked()
                    .map_or(0.0, |shape| f64::from(shape[2].saturating_sub(1)));
                end.camera.focus_xyz[2] = end.slices_xyz[2];
                (6.0, vec![start, end])
            }
            "x-slice" | "y-slice" => {
                let axis = usize::from(template == "y-slice");
                let mut start = base.clone();
                let mut end = base.clone();
                start.slices_xyz[axis] = 0.0;
                start.camera.focus_xyz[axis] = 0.0;
                end.slices_xyz[axis] = self
                    .voxel_shape
                    .get_untracked()
                    .map_or(0.0, |shape| f64::from(shape[axis].saturating_sub(1)));
                end.camera.focus_xyz[axis] = end.slices_xyz[axis];
                (6.0, vec![start, end])
            }
            "hold" => (3.0, vec![base.clone(), base]),
            "round-trip" => {
                let mut scenes = project
                    .scene_keyframes
                    .iter()
                    .map(|keyframe| keyframe.scene.clone())
                    .collect::<Vec<_>>();
                scenes.extend(scenes.iter().rev().skip(1).cloned().collect::<Vec<_>>());
                (project.duration_seconds.max(1.0) * 2.0, scenes)
            }
            _ => return,
        };
        let last = scenes.len().saturating_sub(1).max(1);
        project.duration_seconds = duration;
        project.tracks.clear();
        project.scene_keyframes = scenes
            .into_iter()
            .enumerate()
            .map(|(index, scene)| MovieSceneKeyframe {
                id: format!("template-{}-{index}", js_sys::Date::now() as u64),
                at_seconds: duration * index as f64 / last as f64,
                easing_to_next: MovieEasing::Smooth,
                scene,
            })
            .collect();
        self.save_movie(project);
    }

    fn update_movie_render_settings(
        self,
        width: u32,
        height: u32,
        fps: u32,
        format: MovieOutputFormat,
    ) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        project.default_render.width = width.clamp(16, 8192);
        project.default_render.height = height.clamp(16, 8192);
        project.default_render.frames_per_second = fps.clamp(1, 240);
        project.default_render.format = format;
        self.save_movie(project);
    }

    fn update_movie_overlays(self, scale_bar: bool, timestamp: bool, title: Option<String>) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let title = title.and_then(|value| {
            let value = value.trim().to_owned();
            (!value.is_empty()).then_some(value)
        });
        for keyframe in &mut project.scene_keyframes {
            let scale_unit = keyframe.scene.overlays.scale_unit.clone();
            keyframe.scene.overlays = MovieOverlayState {
                scale_bar,
                scale_unit,
                timestamp,
                title: title.clone(),
            };
        }
        self.save_movie(project);
    }

    fn add_movie_property_track(self, kind: &str) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let (Some(first), Some(last)) = (
            project.scene_keyframes.first().map(|value| &value.scene),
            project.scene_keyframes.last().map(|value| &value.scene),
        ) else {
            return;
        };
        let duration = project.duration_seconds;
        let scalar = |from, to| {
            vec![
                ScalarKeyframe {
                    at_seconds: 0.0,
                    value: from,
                    easing_to_next: MovieEasing::Smooth,
                },
                ScalarKeyframe {
                    at_seconds: duration,
                    value: to,
                    easing_to_next: MovieEasing::Smooth,
                },
            ]
        };
        let track = match kind {
            "orientation" => MovieTrack::CameraOrientation {
                keyframes: vec![
                    QuaternionKeyframe {
                        at_seconds: 0.0,
                        value: first.camera.orientation,
                        easing_to_next: MovieEasing::Smooth,
                    },
                    QuaternionKeyframe {
                        at_seconds: duration,
                        value: last.camera.orientation,
                        easing_to_next: MovieEasing::Smooth,
                    },
                ],
            },
            "focus" => MovieTrack::CameraFocus {
                keyframes: vec![
                    Vec3Keyframe {
                        at_seconds: 0.0,
                        value: first.camera.focus_xyz,
                        easing_to_next: MovieEasing::Smooth,
                    },
                    Vec3Keyframe {
                        at_seconds: duration,
                        value: last.camera.focus_xyz,
                        easing_to_next: MovieEasing::Smooth,
                    },
                ],
            },
            "zoom" => MovieTrack::CameraZoom {
                keyframes: scalar(first.camera.zoom, last.camera.zoom),
            },
            "time" => MovieTrack::Timepoint {
                keyframes: vec![
                    U32Keyframe {
                        at_seconds: 0.0,
                        value: first.timepoint,
                        easing_to_next: MovieEasing::Linear,
                    },
                    U32Keyframe {
                        at_seconds: duration,
                        value: last.timepoint,
                        easing_to_next: MovieEasing::Linear,
                    },
                ],
            },
            "depth" => MovieTrack::DepthScale {
                keyframes: scalar(first.depth_scale, last.depth_scale),
            },
            "slice-x" | "slice-y" | "slice-z" => {
                let axis = match kind {
                    "slice-x" => 0,
                    "slice-y" => 1,
                    _ => 2,
                };
                MovieTrack::SlicePosition {
                    axis,
                    keyframes: scalar(
                        first.slices_xyz[axis as usize] as f32,
                        last.slices_xyz[axis as usize] as f32,
                    ),
                }
            }
            _ => return,
        };
        project.tracks.push(track);
        self.save_movie(project);
    }

    fn remove_movie_track(self, index: usize) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        if index < project.tracks.len() {
            project.tracks.remove(index);
            self.save_movie(project);
        }
    }

    fn render_movie(self) {
        let Some(project) = self.movie.get_untracked() else {
            return;
        };
        let extension = match project.default_render.format {
            MovieOutputFormat::Mp4H264 => "mp4",
            MovieOutputFormat::WebmVp9 => "webm",
            MovieOutputFormat::PngSequence => "frames",
            MovieOutputFormat::TiffSequence => "tiff-frames",
            MovieOutputFormat::RoztFrames => "rozt-frames",
        };
        let stem = project
            .name
            .chars()
            .map(|value| {
                if value.is_ascii_alphanumeric() || matches!(value, '-' | '_') {
                    value
                } else {
                    '-'
                }
            })
            .collect::<String>();
        let filename = format!(
            "{}.{}",
            stem.trim_matches('-')
                .to_lowercase()
                .chars()
                .take(80)
                .collect::<String>(),
            extension
        );
        let request = JobSubmission {
            definition_id: "movie.render".into(),
            input_dataset: project.dataset_id.clone(),
            payload: serde_json::to_value(MovieRenderJobPayload {
                project_id: project.id,
                project_revision: project.revision,
                filename,
                settings: project.default_render,
                project: None,
            })
            .unwrap(),
            output: JobOutputTarget::default(),
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(job) => {
                    self.selected_job.set(None);
                    self.show_jobs();
                    self.select_job(job.id);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn replace_movie_keyframe(self, id: String) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let overlays = project
            .scene_keyframes
            .first()
            .map(|keyframe| keyframe.scene.overlays.clone())
            .unwrap_or_default();
        let mut scene = self.current_scientific_scene();
        scene.overlays = overlays;
        if let Some(keyframe) = project
            .scene_keyframes
            .iter_mut()
            .find(|value| value.id == id)
        {
            keyframe.scene = scene;
            self.save_movie(project);
        }
    }

    fn duplicate_movie_keyframe(self, id: String) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let Some(index) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == id)
        else {
            return;
        };
        let mut duplicate = project.scene_keyframes[index].clone();
        duplicate.id = format!("kf-{}-copy", js_sys::Date::now() as u64);
        let next_time = project
            .scene_keyframes
            .get(index + 1)
            .map(|value| value.at_seconds);
        duplicate.at_seconds = next_time.map_or_else(
            || {
                project.duration_seconds += 1.0;
                project.duration_seconds
            },
            |next| (project.scene_keyframes[index].at_seconds + next) * 0.5,
        );
        project.scene_keyframes.insert(index + 1, duplicate);
        self.save_movie(project);
    }

    fn reorder_movie_keyframe(self, dragged_id: String, target_id: String) {
        if dragged_id == target_id {
            return;
        }
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let Some(from) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == dragged_id)
        else {
            return;
        };
        let Some(mut to) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == target_id)
        else {
            return;
        };
        let times = project
            .scene_keyframes
            .iter()
            .map(|value| value.at_seconds)
            .collect::<Vec<_>>();
        let frame = project.scene_keyframes.remove(from);
        if from < to {
            to -= 1;
        }
        project.scene_keyframes.insert(to, frame);
        for (keyframe, at_seconds) in project.scene_keyframes.iter_mut().zip(times) {
            keyframe.at_seconds = at_seconds;
        }
        self.save_movie(project);
    }

    fn set_movie_transition(self, id: String, duration: f64, easing: MovieEasing) {
        if !duration.is_finite() || duration < 0.0 {
            self.fail("transition duration must be zero or greater");
            return;
        }
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        let Some(index) = project
            .scene_keyframes
            .iter()
            .position(|value| value.id == id)
        else {
            return;
        };
        project.scene_keyframes[index].easing_to_next = easing;
        if index + 1 < project.scene_keyframes.len() {
            let old_next = project.scene_keyframes[index + 1].at_seconds;
            let new_next = project.scene_keyframes[index].at_seconds + duration;
            let shift = new_next - old_next;
            for keyframe in &mut project.scene_keyframes[index + 1..] {
                keyframe.at_seconds = (keyframe.at_seconds + shift).max(0.0);
            }
            project.duration_seconds = (project.duration_seconds + shift)
                .max(
                    project
                        .scene_keyframes
                        .last()
                        .map_or(0.01, |value| value.at_seconds),
                )
                .max(0.01);
        }
        self.save_movie(project);
    }

    fn delete_movie_keyframe(self, id: String) {
        let Some(mut project) = self.movie.get_untracked() else {
            return;
        };
        if project.scene_keyframes.len() <= 1 {
            self.fail("a movie needs at least one keyframe");
            return;
        }
        project.scene_keyframes.retain(|value| value.id != id);
        self.save_movie(project);
    }

    fn seek_movie(self, seconds: f64) {
        let Some(project) = self.movie.get_untracked() else {
            return;
        };
        let seconds = seconds.clamp(0.0, project.duration_seconds);
        self.movie_time.set(seconds);
        match project.evaluate(seconds) {
            Ok(scene) => self.apply_movie_scene(scene),
            Err(error) => self.fail(error.to_string()),
        }
    }

    fn preview_movie(self) {
        let Some(project) = self.movie.get_untracked() else {
            return;
        };
        let generation = self.movie_preview_generation.get_value().wrapping_add(1);
        self.movie_preview_generation.set_value(generation);
        self.movie_playing.set(true);
        let start = js_sys::Date::now();
        spawn_local(async move {
            loop {
                if self.movie_preview_generation.get_value() != generation {
                    break;
                }
                let seconds = (js_sys::Date::now() - start) / 1000.0;
                if seconds >= project.duration_seconds {
                    self.seek_movie(project.duration_seconds);
                    break;
                }
                self.seek_movie(seconds);
                gloo_timers::future::TimeoutFuture::new(33).await;
            }
            if self.movie_preview_generation.get_value() == generation {
                self.movie_playing.set(false);
            }
        });
    }

    fn stop_movie_preview(self) {
        self.movie_preview_generation
            .update_value(|value| *value = value.wrapping_add(1));
        self.movie_playing.set(false);
    }

    fn delete_movie(self, id: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        spawn_local(async move {
            match delete_request(&movie_url(&origin, &dataset, &id)).await {
                Ok(()) => {
                    if self
                        .movie
                        .get_untracked()
                        .is_some_and(|movie| movie.id == id)
                    {
                        self.movie.set(None);
                        self.movie_frame_scene.set(None);
                    }
                    self.refresh_movies();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn create_sam_training_snapshot(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let schema = self.sam_label_schema.get_untracked();
        let mut latest = HashMap::new();
        for area in self.sam_work_areas.get_untracked() {
            for result in area.published_results {
                if result.label_schema_revision_id.as_deref() == Some(schema.revision_id.as_str())
                    && result.annotation_class.is_some()
                    && !result.final_mask_sha256.is_empty()
                {
                    latest.insert(
                        (area.id.clone(), result.result_name.clone(), result.label_id),
                        AnnotationSnapshotSelection {
                            work_area_id: area.id.clone(),
                            result_name: result.result_name,
                            label_id: result.label_id,
                            split: AnnotationDataSplit::Train,
                        },
                    );
                }
            }
        }
        let mut selections = latest.into_values().collect::<Vec<_>>();
        selections.sort_by(|left, right| {
            left.work_area_id
                .cmp(&right.work_area_id)
                .then(left.result_name.cmp(&right.result_name))
                .then(left.label_id.cmp(&right.label_id))
        });
        if selections.is_empty() {
            self.fail("Save at least one named SAM label before creating a training set");
            return;
        }
        // Keep small annotation sets useful. At five objects and above, reserve every fifth
        // deterministic sample for validation so evaluation does not silently reuse all training
        // objects.
        if selections.len() >= 5 {
            for (index, selection) in selections.iter_mut().enumerate() {
                if (index + 1) % 5 == 0 {
                    selection.split = AnnotationDataSplit::Validation;
                }
            }
        }
        let suggested = format!("{} annotations", selections.len());
        let Some(name) = window()
            .prompt_with_message_and_default("Name this immutable training set", &suggested)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let request = AnnotationSnapshotCreate {
            name,
            label_schema: schema,
            selections,
            split_seed: 0,
            selection_query: Some("all accepted named SAM results in the current schema".into()),
        };
        let origin = self.origin.get_untracked();
        self.status.set("Creating immutable training set…".into());
        spawn_local(async move {
            match post_json::<newvolim_protocol::AnnotationSnapshot, _>(
                &annotation_snapshots_url(&origin, &dataset),
                &request,
            )
            .await
            {
                Ok(snapshot) => {
                    self.status.set(format!(
                        "Training set ‘{}’ created with {} labels",
                        snapshot.name,
                        snapshot.samples.len()
                    ));
                    self.refresh_annotation_snapshots(dataset);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn select_sam_work_area(self, id: Option<String>) {
        let selected = id.and_then(|id| {
            self.sam_work_areas
                .get_untracked()
                .into_iter()
                .find(|area| area.id == id)
        });
        self.sam_work_area.set(selected.clone());
        self.sam_preview.set(None);
        self.sam_corrections.set(Vec::new());
        self.sam_correction_redo.set(Vec::new());
        self.sam_prompt_undo.set(Vec::new());
        self.sam_prompt_redo.set(Vec::new());
        self.sam_mask_tiles.set_value(HashMap::new());
        if let Some(area) = selected {
            self.sam_model_revision_id
                .set(area.model_revision_id.clone());
            if let (Some(schema), Some(class_id)) =
                (area.label_schema.clone(), area.active_class_id)
            {
                self.sam_label_schema.set(schema);
                self.sam_active_class_id.set(class_id);
            }
            self.sam_prompts.set(area.prompts.clone());
            self.sam_mask_session.set(Some(area.mask.clone()));
            self.timepoint.set(area.timepoint);
            let mut focus = self.focus.get_untracked();
            focus[area.plane.axes().2] = f64::from(area.z);
            self.set_focus(focus);
            self.annotation_tool.set(AnnotationTool::SamPositive);
            self.status.set(format!("SAM work area: {}", area.name));
            if area.preview.is_some() {
                let origin = self.origin.get_untracked();
                let dataset = self.dataset.get_untracked().unwrap_or_default();
                let id = area.id;
                spawn_local(async move {
                    if let Ok(bytes) =
                        get_bytes(&sam_work_area_preview_url(&origin, &dataset, &id)).await
                    {
                        if let Ok(preview) = decode_sam_preview_binary(&bytes) {
                            if self
                                .sam_work_area
                                .get_untracked()
                                .as_ref()
                                .is_some_and(|area| area.id == id)
                            {
                                self.sam_candidate.set(preview.selected_candidate);
                                self.sam_preview.set(Some(preview));
                            }
                        }
                    }
                });
            }
        } else {
            self.sam_mask_session.set(None);
            self.sam_prompts.set(SamPromptSet {
                revision: 0,
                z: self.crosshair.get_untracked()[2],
                points: Vec::new(),
                boxes: Vec::new(),
                mask_strokes: Vec::new(),
                mask_session: None,
            });
        }
    }

    fn create_sam_work_area(self, plane: Plane, points: [[f64; 2]; 2]) {
        let (Some(dataset), Some(shape)) = (
            self.dataset.get_untracked(),
            self.voxel_shape.get_untracked(),
        ) else {
            return;
        };
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let bounds = [
            points[0][0].min(points[1][0]).floor().max(0.0) as u32,
            points[0][1].min(points[1][1]).floor().max(0.0) as u32,
            points[0][0]
                .max(points[1][0])
                .ceil()
                .clamp(0.0, f64::from(shape[h_axis])) as u32,
            points[0][1]
                .max(points[1][1])
                .ceil()
                .clamp(0.0, f64::from(shape[v_axis])) as u32,
        ];
        if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            return;
        }
        let suggested = format!("Area {}", self.sam_work_areas.get_untracked().len() + 1);
        let name = window()
            .prompt_with_message_and_default("Name this SAM work area", &suggested)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let Some(name) = name else {
            self.annotation_draft.set(Vec::new());
            return;
        };
        let request = SamWorkAreaCreate {
            name,
            timepoint: self.timepoint.get_untracked(),
            plane,
            z: self.crosshair.get_untracked()[cut_axis],
            bounds,
            image_recipe: self.sam_image_recipe(),
            model_revision_id: self.sam_model_revision_id.get_untracked(),
            label_schema: Some(self.sam_label_schema.get_untracked()),
            active_class_id: Some(self.sam_active_class_id.get_untracked()),
        };
        let origin = self.origin.get_untracked();
        self.sam_inference.set(true);
        self.status.set("Creating SAM work area…".into());
        spawn_local(async move {
            match post_json::<SamWorkArea, _>(&sam_work_areas_url(&origin, &dataset), &request)
                .await
            {
                Ok(area) => {
                    self.sam_inference.set(false);
                    self.annotation_draft.set(Vec::new());
                    self.sam_work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    self.sam_work_areas.update(|areas| areas.push(area.clone()));
                    self.select_sam_work_area(Some(area.id));
                }
                Err(message) => {
                    self.sam_inference.set(false);
                    self.annotation_draft.set(Vec::new());
                    self.fail(message);
                }
            }
        });
    }

    fn delete_sam_work_area_by_id(self, id: String) {
        let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            self.sam_work_areas
                .get_untracked()
                .into_iter()
                .find(|area| area.id == id),
        ) else {
            return;
        };
        if !window()
            .confirm_with_message(&format!(
                "Delete SAM work area ‘{}’? Published segmentations are retained.",
                area.name
            ))
            .unwrap_or(false)
        {
            return;
        }
        // Remove the area before waiting for the request. On large 3D datasets the browser may
        // have many tile requests ahead of this mutation, and leaving the area clickable makes a
        // successful first click look ignored and invites duplicate DELETE requests.
        let deleted_active = self
            .sam_work_area
            .get_untracked()
            .is_some_and(|selected| selected.id == area.id);
        let previous_tool = self.annotation_tool.get_untracked();
        self.sam_work_areas_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.sam_work_areas
            .update(|areas| areas.retain(|item| item.id != area.id));
        if deleted_active {
            self.select_sam_work_area(None);
            self.annotation_tool.set(AnnotationTool::SamArea);
        }
        self.status
            .set(format!("Deleting SAM work area ‘{}’…", area.name));
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match delete_request(&sam_work_area_url(&origin, &dataset, &area.id)).await {
                Ok(()) => {
                    self.sam_work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    self.status.set(if deleted_active {
                        "SAM work area deleted; draw or select another area".into()
                    } else {
                        format!("Deleted SAM work area ‘{}’", area.name)
                    });
                }
                Err(message) => {
                    self.sam_work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    self.sam_work_areas.update(|areas| {
                        if !areas.iter().any(|item| item.id == area.id) {
                            areas.push(area.clone());
                            areas.sort_by(|left, right| {
                                left.name.cmp(&right.name).then(left.id.cmp(&right.id))
                            });
                        }
                    });
                    if deleted_active && self.sam_work_area.get_untracked().is_none() {
                        self.select_sam_work_area(Some(area.id.clone()));
                        self.annotation_tool.set(previous_tool);
                    }
                    self.fail(format!("Could not delete SAM work area: {message}"));
                }
            }
        });
    }

    fn queue_sam_work_area_save(self) {
        if self.sam_work_area.get_untracked().is_none() {
            return;
        }
        self.sam_area_save_dirty.set(true);
        if self.sam_area_save_inflight.get_untracked() {
            return;
        }
        self.save_sam_work_area();
    }

    fn set_sam_annotation_type(self, class_id: u32) {
        if self
            .sam_label_schema
            .get_untracked()
            .classes
            .iter()
            .any(|class| class.class_id == class_id && !class.disabled)
        {
            self.sam_active_class_id.set(class_id);
            self.sam_preview.set(None);
            self.sam_corrections.set(Vec::new());
            self.sam_correction_redo.set(Vec::new());
            self.queue_sam_work_area_save();
        }
    }

    fn new_sam_annotation_type(self) {
        let Some(name) = window()
            .prompt_with_message("Name the new annotation type")
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let mut schema = self.sam_label_schema.get_untracked();
        if schema
            .classes
            .iter()
            .any(|class| class.name.eq_ignore_ascii_case(&name))
        {
            self.status
                .set(format!("Annotation type ‘{name}’ already exists"));
            return;
        }
        let class_id = schema
            .classes
            .iter()
            .map(|class| class.class_id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(1);
        let palette = [
            [55, 196, 255, 255],
            [255, 111, 97, 255],
            [126, 211, 33, 255],
            [190, 120, 255, 255],
            [255, 193, 7, 255],
        ];
        schema.classes.push(AnnotationClassDefinition {
            class_id,
            name: name.clone(),
            color_rgba: palette[(class_id as usize - 1) % palette.len()],
            parent_class_id: None,
            description: None,
            ontology_term: None,
            disabled: false,
        });
        schema.revision_id = format!("user-{}", js_sys::Date::now() as u64);
        self.sam_label_schema.set(schema);
        self.sam_active_class_id.set(class_id);
        self.sam_preview.set(None);
        self.sam_corrections.set(Vec::new());
        self.sam_correction_redo.set(Vec::new());
        self.queue_sam_work_area_save();
        self.status
            .set(format!("Annotation type ‘{name}’ selected"));
    }

    fn rename_sam_annotation_type(self) {
        let class_id = self.sam_active_class_id.get_untracked();
        let current = self
            .sam_label_schema
            .get_untracked()
            .classes
            .iter()
            .find(|class| class.class_id == class_id)
            .map(|class| class.name.clone())
            .unwrap_or_default();
        let Some(name) = window()
            .prompt_with_message_and_default("Rename this annotation type", &current)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let mut schema = self.sam_label_schema.get_untracked();
        if schema
            .classes
            .iter()
            .any(|class| class.class_id != class_id && class.name.eq_ignore_ascii_case(&name))
        {
            self.status
                .set(format!("Annotation type ‘{name}’ already exists"));
            return;
        }
        if let Some(class) = schema
            .classes
            .iter_mut()
            .find(|class| class.class_id == class_id)
        {
            class.name = name.clone();
            schema.revision_id = format!("user-{}", js_sys::Date::now() as u64);
            self.sam_label_schema.set(schema);
            self.queue_sam_work_area_save();
            self.status
                .set(format!("Annotation type renamed to ‘{name}’"));
        }
    }

    fn save_sam_work_area(self) {
        let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            self.sam_work_area.get_untracked(),
        ) else {
            return;
        };
        self.sam_area_save_dirty.set(false);
        self.sam_area_save_inflight.set(true);
        let id = area.id.clone();
        let request = SamWorkAreaUpdate {
            expected_revision: area.revision,
            name: area.name,
            image_recipe: self.sam_image_recipe(),
            prompts: self.sam_prompts.get_untracked(),
            model_revision_id: self.sam_model_revision_id.get_untracked(),
            label_schema: Some(self.sam_label_schema.get_untracked()),
            active_class_id: Some(self.sam_active_class_id.get_untracked()),
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let saved_ok = match patch_json::<SamWorkArea, _>(
                &sam_work_area_url(&origin, &dataset, &id),
                &request,
            )
            .await
            {
                Ok(mut saved) => {
                    self.sam_work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    let current_prompts = self.sam_prompts.get_untracked();
                    if current_prompts.revision != saved.prompts.revision {
                        saved.prompts = current_prompts;
                    }
                    self.sam_work_areas.update(|areas| {
                        if let Some(item) = areas.iter_mut().find(|item| item.id == id) {
                            *item = saved.clone();
                        }
                    });
                    if self
                        .sam_work_area
                        .get_untracked()
                        .as_ref()
                        .is_some_and(|area| area.id == id)
                    {
                        self.sam_work_area.set(Some(saved));
                    }
                    true
                }
                Err(message) => {
                    self.fail(message);
                    false
                }
            };
            self.sam_area_save_inflight.set(false);
            if self.sam_area_save_dirty.get_untracked() {
                self.save_sam_work_area();
            } else if self.sam_preview_after_save.get_value() {
                self.sam_preview_after_save.set_value(false);
                self.sam_inference.set(false);
                if saved_ok {
                    self.request_sam_preview();
                }
            } else if saved_ok {
                self.status.set("SAM prompts saved; press Preview".into());
            }
        });
    }

    fn refresh_features(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = features_url(&self.origin.get_untracked(), &dataset);
        self.feature_loading.set(true);
        self.update_busy();
        spawn_local(async move {
            match get_json::<FeatureManifest>(&url).await {
                Ok(manifest) => {
                    if self.dataset.get_untracked().as_ref() != Some(&dataset) {
                        return;
                    }
                    self.segmentations.set(manifest.segmentations.clone());
                    let tracking = manifest.tracking.clone();
                    self.tracking.set(tracking.clone());
                    self.selected_track.set(None);
                    self.track_lineage.set(None);
                    self.lineage_overview.set(Vec::new());
                    self.trails
                        .set(PerPlane::from_fn(|_| PaneTrails::default()));
                    // Feature discovery can be refreshed while the user is working (for example
                    // when a job publishes output). Reconcile metadata by stable layer name;
                    // replacing the vector used to erase visibility, selection and 3D highlight
                    // a few seconds after the user changed them.
                    let mut previous = self
                        .label_layers
                        .get_untracked()
                        .into_iter()
                        .map(|layer| (layer.summary.name.clone(), layer))
                        .collect::<HashMap<_, _>>();
                    self.label_layers.set(
                        manifest
                            .labels
                            .into_iter()
                            .map(|summary| {
                                if let Some(mut layer) = previous.remove(&summary.name) {
                                    layer.summary = summary;
                                    layer
                                } else {
                                    LabelUiState {
                                        summary,
                                        expanded: false,
                                        // Labels can be much larger than the image tiles. List
                                        // them initially, but load pixels only after enabling one.
                                        visible: false,
                                        opacity: 0.65,
                                        color_domain: None,
                                        outline: false,
                                        hover_outline: false,
                                        show_fragments: false,
                                        isolate: false,
                                        show_all_3d: false,
                                        all_3d_surface_only: false,
                                        all_3d_excludes_volume_boundary: false,
                                        shade_all_3d: true,
                                        highlight_selected_3d: true,
                                        selected_3d_color: None,
                                        shade_selected_3d: true,
                                        selected_surface_only: false,
                                        selected_surface_excludes_volume_boundary: false,
                                        selected: None,
                                        additional_selected: Vec::new(),
                                        review: None,
                                        toggled_only: false,
                                        segment_map: None,
                                        merge_pick: None,
                                    }
                                }
                            })
                            .collect(),
                    );
                    let object_colors = assign_distinct_colors(
                        manifest.objects.iter().map(|summary| summary.name.as_str()),
                        self.layers
                            .get_untracked()
                            .into_iter()
                            .flat_map(|layer| layer.channels)
                            .map(|channel| channel.color_srgb),
                    );
                    let mut previous_objects = self
                        .object_layers
                        .get_untracked()
                        .into_iter()
                        .map(|layer| (layer.summary.name.clone(), layer))
                        .collect::<HashMap<_, _>>();
                    self.object_layers.set(
                        manifest
                            .objects
                            .into_iter()
                            .map(|summary| {
                                if let Some(mut layer) = previous_objects.remove(&summary.name) {
                                    let old_filters = layer
                                        .summary
                                        .columns
                                        .iter()
                                        .zip(layer.filters.iter().copied())
                                        .map(|(column, filter)| (column.name.clone(), filter))
                                        .collect::<HashMap<_, _>>();
                                    layer.filters = summary
                                        .columns
                                        .iter()
                                        .map(|column| {
                                            old_filters.get(&column.name).copied().flatten()
                                        })
                                        .collect();
                                    layer.summary = summary;
                                    return layer;
                                }
                                let filters = vec![None; summary.columns.len()];
                                let size_by = default_size_column(&summary);
                                // A detections table is coloured by track, in the colours of
                                // its track-label layer.
                                let track_column = tracking
                                    .iter()
                                    .find(|set| set.detections == summary.name)
                                    .and_then(|set| {
                                        summary
                                            .columns
                                            .iter()
                                            .position(|column| column.name == set.track_column)
                                    });
                                ObjectUiState {
                                    color: object_colors[&summary.name],
                                    summary,
                                    expanded: false,
                                    visible: false,
                                    opacity: 0.9,
                                    size: 7.0,
                                    slab: 8.0,
                                    color_by: track_column,
                                    categorical: track_column.is_some(),
                                    size_by,
                                    filters,
                                    plane_points: PerPlane::from_fn(|_| Vec::new()),
                                    plane_totals: PerPlane::from_fn(|_| 0),
                                    plane_too_dense: PerPlane::from_fn(|_| false),
                                    plane_decimated: PerPlane::from_fn(|_| false),
                                    selected: None,
                                    isolate_selected_3d: false,
                                    review: None,
                                    display_mode: ObjectDisplayMode::All,
                                }
                            })
                            .collect(),
                    );
                    let mut previous_tables = self
                        .measurement_tables
                        .get_untracked()
                        .into_iter()
                        .map(|table| (table.summary.name.clone(), table))
                        .collect::<HashMap<_, _>>();
                    self.measurement_tables.set(
                        manifest
                            .tables
                            .into_iter()
                            .map(|summary| {
                                if let Some(mut table) = previous_tables.remove(&summary.name) {
                                    table.summary = summary;
                                    table
                                } else {
                                    MeasurementUiState {
                                        summary,
                                        expanded: false,
                                        color_by: None,
                                        filter: None,
                                    }
                                }
                            })
                            .collect(),
                    );
                    self.feature_generation
                        .update(|value| *value = value.wrapping_add(1));
                    self.refresh_object_reviews();
                    self.refresh_label_reviews();
                    self.refresh_segment_maps(false);
                    self.refresh_segmentation_trash();
                    request_animation_frame(move || {
                        if self.dataset.get_untracked().as_ref() == Some(&dataset) {
                            self.feature_loading.set(false);
                            self.update_busy();
                            self.try_apply_pending_shared_view();
                            self.finish_pending_tab_refresh(&dataset);
                            self.try_apply_pending_tab_snapshot();
                        }
                    });
                }
                Err(message) => {
                    if self.dataset.get_untracked().as_ref() == Some(&dataset) {
                        self.feature_loading.set(false);
                        self.update_busy();
                        self.finish_pending_tab_refresh(&dataset);
                        self.try_apply_pending_tab_snapshot();
                        self.fail(format!("feature layers: {message}"));
                    }
                }
            }
        });
    }

    fn refresh_object_reviews(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        for name in self
            .object_layers
            .get_untracked()
            .into_iter()
            .map(|layer| layer.summary.name)
        {
            let url = object_review_url(&origin, &dataset, &name);
            spawn_local(async move {
                match get_json::<ReviewSummary>(&url).await {
                    Ok(review) => {
                        let changed = self
                            .object_layers
                            .get_untracked()
                            .iter()
                            .find(|layer| layer.summary.name == name)
                            .is_some_and(|layer| {
                                layer
                                    .review
                                    .as_ref()
                                    .is_none_or(|old| old.revision != review.revision)
                            });
                        if !changed {
                            return;
                        }
                        self.object_layers.update(|layers| {
                            if let Some(layer) =
                                layers.iter_mut().find(|layer| layer.summary.name == name)
                            {
                                layer.review = Some(review);
                            }
                        });
                        self.reload_object_layer(name.clone());
                        self.tile_generation
                            .update(|value| *value = value.wrapping_add(1));
                    }
                    Err(message) => self.fail(format!("object review: {message}")),
                }
            });
        }
    }

    fn refresh_label_reviews(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let labels = self
            .segmentations
            .get_untracked()
            .into_iter()
            .filter(|result| result.objects.is_none())
            .filter_map(|result| result.label)
            .collect::<Vec<_>>();
        for name in labels {
            let url = label_review_url(&origin, &dataset, &name);
            spawn_local(async move {
                if let Ok(review) = get_json::<ReviewSummary>(&url).await {
                    let changed = self
                        .label_layers
                        .get_untracked()
                        .iter()
                        .find(|layer| layer.summary.name == name)
                        .and_then(|layer| layer.review.as_ref())
                        .is_some_and(|old| old.revision != review.revision);
                    self.label_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(review);
                        }
                    });
                    if changed {
                        self.tile_generation
                            .update(|value| *value = value.wrapping_add(1));
                    }
                }
            });
        }
    }

    /// Fetch every label's segment map status (`visible_only`: just the visible labels that
    /// have a map, for the periodic multi-client refresh). The revision is part of the tile URL,
    /// so a changed map redraws its tiles.
    fn refresh_segment_maps(self, visible_only: bool) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let names = self
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| !visible_only || layer.visible)
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        for name in names {
            let url = segment_map_url(&origin, &dataset, &name);
            spawn_local(async move {
                if let Ok(status) = get_json::<SegmentMapStatus>(&url).await {
                    self.set_segment_map_status(&name, status);
                }
            });
        }
    }

    fn set_segment_map_status(self, name: &str, status: SegmentMapStatus) {
        let changed = self
            .label_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .is_some_and(|layer| layer.segment_map.as_ref() != Some(&status));
        if !changed {
            return;
        }
        self.label_layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.summary.name == name) {
                // The selection names a segment id that an edit may have retired.
                if layer.segment_map.as_ref().is_some_and(|old| {
                    (old.present || status.present) && old.revision != status.revision
                }) {
                    layer.selected = None;
                    layer.additional_selected.clear();
                }
                if let Some(graph) = &layer.summary.identity_graph {
                    let partition_relations = graph
                        .relations
                        .iter()
                        .filter(|relation| relation.kind == ngff_label_map::RelationKind::Partition)
                        .map(|relation| relation.name.as_str())
                        .collect::<std::collections::BTreeSet<_>>();
                    for generation in layer.summary.identity_generations.values_mut() {
                        for component in &mut generation.0 {
                            if partition_relations.contains(component.relation.as_str()) {
                                component.revision = status.revision;
                            }
                        }
                    }
                }
                layer.segment_map = Some(status);
            }
        });
        self.tile_generation
            .update(|value| *value = value.wrapping_add(1));
    }

    /// The label's segment map revision to put in tile URLs.
    fn segment_map_revision(layer: &LabelUiState) -> Option<u64> {
        layer
            .segment_map
            .as_ref()
            .and_then(|status| (status.revision > 0).then_some(status.revision))
    }

    fn identity_generation(layer: &LabelUiState) -> Option<&ngff_label_map::Generation> {
        let target = layer.color_domain.as_ref().or_else(|| {
            layer
                .summary
                .identity_graph
                .as_ref()
                .map(|graph| &graph.default_display_domain)
        })?;
        layer.summary.identity_generations.get(target)
    }

    fn selection_generation(
        layer: &LabelUiState,
        selected: &LabelInspection,
    ) -> Option<ngff_label_map::Generation> {
        selected
            .display_entity
            .as_ref()
            .and_then(|entity| layer.summary.identity_generations.get(&entity.domain))
            .or_else(|| Self::identity_generation(layer))
            .cloned()
    }

    /// Merge segments `a` and `b` of label `name` at the revision this client last saw.
    fn merge_segments(self, name: String, a: u64, b: u64) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let expected_revision = self
            .label_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision))
            .unwrap_or(0);
        let url = format!(
            "{}/merge",
            segment_map_url(&self.origin.get_untracked(), &dataset, &name)
        );
        spawn_local(async move {
            let request = SegmentMergeRequest {
                expected_revision,
                a,
                b,
            };
            match post_json::<SegmentMapEditResponse, _>(&url, &request).await {
                Ok(response) => self.set_segment_map_status(&name, response.status),
                Err(message) => {
                    self.fail(format!("merge {a} + {b}: {message}"));
                    self.refresh_segment_maps(false);
                }
            }
        });
    }

    /// Undo the latest live edit of label `name`'s segment map.
    fn undo_segment_map(self, name: String) {
        let (Some(dataset), Some(expected_revision)) = (
            self.dataset.get_untracked(),
            self.label_layers
                .get_untracked()
                .iter()
                .find(|layer| layer.summary.name == name)
                .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision)),
        ) else {
            return;
        };
        let url = format!(
            "{}/undo",
            segment_map_url(&self.origin.get_untracked(), &dataset, &name)
        );
        spawn_local(async move {
            match post_json::<SegmentMapEditResponse, _>(
                &url,
                &SegmentUndoRequest { expected_revision },
            )
            .await
            {
                Ok(response) => self.set_segment_map_status(&name, response.status),
                Err(message) => {
                    self.fail(format!("undo merge: {message}"));
                    self.refresh_segment_maps(false);
                }
            }
        });
    }

    fn mutate_label_review(self, name: String, ids: Vec<u64>, operation: ReviewOperation) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let Some(layer) = self
            .label_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review.clone() else {
            return;
        };
        let timepoint = self.timepoint.get_untracked();
        let entities = layer
            .summary
            .identity_graph
            .as_ref()
            .and_then(|graph| {
                let domain = graph.default_display_domain.clone();
                let scope = graph.domains.get(&domain)?.scope;
                Some(
                    ids.iter()
                        .copied()
                        .map(|local_id| ngff_label_map::EntityKey {
                            domain: domain.clone(),
                            id: match scope {
                                ngff_label_map::IdScope::Dataset => {
                                    ngff_label_map::ScopedId::dataset(local_id)
                                }
                                ngff_label_map::IdScope::Timepoint => {
                                    ngff_label_map::ScopedId::at_time(timepoint, local_id)
                                }
                            },
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        let url = label_review_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match patch_json::<ReviewSummary, _>(
                &url,
                &ReviewMutation {
                    expected_revision: review.revision,
                    ids,
                    entities,
                    operation,
                },
            )
            .await
            {
                Ok(updated) => {
                    self.label_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(updated);
                        }
                    });
                    self.tile_generation
                        .update(|value| *value = value.wrapping_add(1));
                }
                Err(message) => {
                    self.fail(message);
                    self.refresh_label_reviews();
                }
            }
        });
    }

    fn mutate_object_review(self, name: String, ids: Vec<u64>, operation: ReviewOperation) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let Some(layer) = self
            .object_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let Some(review) = layer.review.clone() else {
            return;
        };
        let entities = layer
            .summary
            .identity_domain
            .as_ref()
            .map(|domain| {
                ids.iter()
                    .copied()
                    .map(|local_id| ngff_label_map::EntityKey {
                        domain: domain.clone(),
                        id: ngff_label_map::ScopedId::dataset(local_id),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let deleted_id = (operation == ReviewOperation::Delete)
            .then(|| ids.first().copied())
            .flatten();
        let url = object_review_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match patch_json::<ReviewSummary, _>(
                &url,
                &ReviewMutation {
                    expected_revision: review.revision,
                    ids,
                    entities,
                    operation,
                },
            )
            .await
            {
                Ok(updated) => {
                    self.object_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(updated);
                            layer.selected = None;
                        }
                    });
                    self.reload_object_layer(name.clone());
                    self.feature_generation
                        .update(|value| *value = value.wrapping_add(1));
                    if let Some(id) = deleted_id {
                        self.review_undo_toast.set(Some((name.clone(), id)));
                    } else if operation == ReviewOperation::Restore {
                        self.review_undo_toast.set(None);
                    }
                }
                Err(message) => {
                    self.fail(message);
                    self.refresh_object_reviews();
                    self.reload_object_layer(name);
                }
            }
        });
    }

    fn trash_segmentation(self, name: String) {
        let segmentation = self
            .segmentations
            .get_untracked()
            .into_iter()
            .find(|segmentation| segmentation.name == name);
        let contents = segmentation
            .map(|segmentation| {
                let mut groups = Vec::new();
                if let Some(label) = segmentation.label {
                    groups.push(format!("labels/{label}"));
                }
                if let Some(objects) = segmentation.objects {
                    groups.push(format!("tables/{objects} (including review state)"));
                }
                groups.join(" and ")
            })
            .filter(|groups| !groups.is_empty())
            .unwrap_or_else(|| "its label, object, and review groups".into());
        if !window()
            .confirm_with_message(&format!(
                "Move segmentation result ‘{name}’ to this dataset's trash?\n\nThis moves {contents}."
            ))
            .unwrap_or(false)
        {
            return;
        }
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = segmentation_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match delete_request(&url).await {
                Ok(()) => {
                    if self
                        .gate_editor
                        .get_untracked()
                        .is_some_and(|editor| editor.object_name == name)
                    {
                        self.close_gate_editor();
                    }
                    self.refresh_features();
                    self.refresh_segmentation_trash();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn refresh_segmentation_trash(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = segmentation_trash_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            match get_json::<Vec<TrashEntry>>(&url).await {
                Ok(entries) => self.segmentation_trash.set(entries),
                Err(message) => self.fail(format!("segmentation trash: {message}")),
            }
        });
    }

    fn restore_segmentation(self, id: String) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = segmentation_restore_url(&self.origin.get_untracked(), &dataset, &id);
        spawn_local(async move {
            match post_json::<TrashEntry, _>(&url, &()).await {
                Ok(_) => {
                    self.refresh_features();
                    self.refresh_segmentation_trash();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn open_gate_editor(self, name: String) {
        let Some(layer) = self
            .object_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        else {
            return;
        };
        let numeric = gateable_columns(&layer, &self.tracking.get_untracked());
        let Some(x) = numeric.first().cloned() else {
            self.fail("gating requires a numeric column");
            return;
        };
        let y = numeric.get(1).cloned().or_else(|| Some(x.clone()));
        self.gate_polygon_draft.set(Vec::new());
        self.gate_editor.set(Some(GateEditorState {
            object_name: name,
            kind: GatePlotKind::Histogram,
            x,
            y,
            color: None,
            lut: MeasurementLut::default(),
            gate: GateDefinition::default(),
            response: None,
            loading: true,
            error: None,
        }));
        let current_preset = self.pane_preset.get_untracked();
        if !matches!(
            current_preset,
            PanePreset::VolumeGate | PanePreset::TwoDGate
        ) {
            self.previous_preset.set_value(Some(current_preset));
            if self
                .voxel_shape
                .get_untracked()
                .is_some_and(|shape| shape[2] > 1)
            {
                self.view_mode.set(ViewMode::Grid);
                self.pane_preset.set(PanePreset::VolumeGate);
            } else {
                self.view_mode.set(ViewMode::Xy);
                self.pane_preset.set(PanePreset::TwoDGate);
            }
        }
        self.relayout();
        self.request_gate_plot();
    }

    fn close_gate_editor(self) {
        self.gate_editor.set(None);
        self.gate_polygon_draft.set(Vec::new());
        self.object_layers.update(|layers| {
            for layer in layers {
                if layer.display_mode == ObjectDisplayMode::Gated {
                    layer.display_mode = ObjectDisplayMode::All;
                }
            }
        });
        let fallback = if self
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] > 1)
        {
            PanePreset::VolumeReview
        } else {
            PanePreset::TwoDReview
        };
        self.set_pane_preset(self.previous_preset.get_value().unwrap_or(fallback));
        self.previous_preset.set_value(None);
    }

    fn request_gate_plot(self) {
        let (Some(dataset), Some(editor)) = (
            self.dataset.get_untracked(),
            self.gate_editor.get_untracked(),
        ) else {
            return;
        };
        let generation = self.gate_generation.get_value().wrapping_add(1);
        self.gate_generation.set_value(generation);
        if let Some(previous) = self.gate_abort.get_value() {
            previous.abort();
        }
        let controller = match web_sys::AbortController::new() {
            Ok(controller) => controller,
            Err(_) => return,
        };
        self.gate_abort.set_value(Some(controller.clone()));
        self.gate_editor.update(|state| {
            if let Some(state) = state {
                state.loading = true;
                state.error = None;
            }
        });
        let url = object_gate_plot_url(&self.origin.get_untracked(), &dataset, &editor.object_name);
        let request = GatePlotRequest {
            kind: editor.kind,
            x: editor.x,
            y: (editor.kind == GatePlotKind::Scatter).then_some(editor.y.unwrap_or_default()),
            color: (editor.kind == GatePlotKind::Scatter)
                .then_some(editor.color)
                .flatten(),
            x_range: None,
            bins: 64,
            gate: editor.gate,
        };
        spawn_local(async move {
            let result =
                post_json_abortable::<GatePlotResponse, _>(&url, &request, &controller.signal())
                    .await;
            if self.gate_generation.get_value() != generation {
                return;
            }
            self.gate_editor.update(|state| {
                if let Some(state) = state {
                    state.loading = false;
                    match result {
                        Ok(response) => state.response = Some(response),
                        Err(message) => state.error = Some(message),
                    }
                }
            });
            self.gate_abort.set_value(None);
            self.feature_generation
                .update(|value| *value = value.wrapping_add(1));
        });
    }

    fn schedule_gate_plot(self) {
        let generation = self.gate_generation.get_value().wrapping_add(1);
        self.gate_generation.set_value(generation);
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.loading = true;
                editor.error = None;
            }
        });
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(100).await;
            if self.gate_generation.get_value() == generation {
                self.request_gate_plot();
            }
        });
    }

    fn apply_gate_to_review(self, operation: GateReviewOperation) {
        let (Some(dataset), Some(editor)) = (
            self.dataset.get_untracked(),
            self.gate_editor.get_untracked(),
        ) else {
            return;
        };
        let Some(review) = self
            .object_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == editor.object_name)
            .and_then(|layer| layer.review.clone())
        else {
            return;
        };
        let name = editor.object_name;
        let evaluate_url = object_gate_evaluate_url(&self.origin.get_untracked(), &dataset, &name);
        let url = object_review_from_gate_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            let evaluated = match post_json::<GateEvaluateResponse, _>(
                &evaluate_url,
                &GateEvaluateRequest {
                    gate: editor.gate.clone(),
                },
            )
            .await
            {
                Ok(evaluated) => evaluated,
                Err(message) => {
                    self.fail(message);
                    return;
                }
            };
            if evaluated.review_revision != review.revision {
                self.fail("Review state changed while evaluating the gate; try again.");
                self.refresh_object_reviews();
                return;
            }
            let changed = evaluated.changed_if_replaced;
            if operation == GateReviewOperation::Replace
                && changed >= 1_000
                && !window()
                    .confirm_with_message(&format!(
                        "Replace the toggled population with {} gated objects? This changes at least {changed} objects.",
                        evaluated.matching
                    ))
                    .unwrap_or(false)
            {
                return;
            }
            match post_json::<ReviewSummary, _>(
                &url,
                &GateReviewMutation {
                    expected_revision: review.revision,
                    gate: None,
                    gate_token: Some(evaluated.gate_token),
                    operation,
                },
            )
            .await
            {
                Ok(updated) => {
                    self.object_layers.update(|layers| {
                        if let Some(layer) =
                            layers.iter_mut().find(|layer| layer.summary.name == name)
                        {
                            layer.review = Some(updated);
                        }
                    });
                    self.reload_object_layer(name.clone());
                    self.request_gate_plot();
                }
                Err(message) => {
                    self.fail(message);
                    self.refresh_object_reviews();
                    self.reload_object_layer(name);
                }
            }
        });
    }

    fn export_objects(self, name: String, population: ExportPopulation) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let gate = (matches!(population, ExportPopulation::Gated))
            .then(|| self.gate_editor.get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        if matches!(population, ExportPopulation::Gated) && gate.is_none() {
            self.fail("Open a gate for this segmentation before exporting gated objects.");
            return;
        }
        let url = object_export_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match post_bytes(&url, &ExportRequest { population, gate }).await {
                Ok(bytes) => {
                    if let Err(message) = download_bytes(&bytes, &format!("{name}-objects.csv")) {
                        self.fail(message);
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn set_gate_kind(self, kind: GatePlotKind) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.kind = kind;
            }
        });
        self.request_gate_plot();
    }

    fn set_gate_axis(self, axis: usize, column: String) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                if axis == 0 {
                    editor.x = column;
                } else {
                    editor.y = Some(column);
                }
            }
        });
        self.request_gate_plot();
    }

    fn set_gate_color(self, column: String) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.color = (!column.is_empty()).then_some(column);
            }
        });
        self.request_gate_plot();
    }

    fn set_gate_lut(self, lut: MeasurementLut) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                editor.lut = lut;
            }
        });
    }

    fn set_range_gate(self, endpoint: usize, value: f64, additive: bool) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                let fallback = editor
                    .response
                    .as_ref()
                    .map(|response| response.x_range)
                    .unwrap_or([value, value]);
                let mut range = editor
                    .gate
                    .all
                    .iter()
                    .find_map(|clause| match clause {
                        GateClause::Range { range } if range.column == editor.x => {
                            Some([range.min, range.max])
                        }
                        _ => None,
                    })
                    .unwrap_or(fallback);
                range[endpoint] = value;
                let column = editor.x.clone();
                if additive {
                    editor.gate.all.retain(|clause| {
                        !matches!(clause, GateClause::Range { range } if range.column == column)
                    });
                } else {
                    editor.gate.all.clear();
                }
                editor.gate.all.push(GateClause::Range {
                    range: RangeGate {
                        column,
                        min: range[0].min(range[1]),
                        max: range[0].max(range[1]),
                    },
                });
            }
        });
        self.schedule_gate_plot();
    }

    fn set_polygon_gate(self, vertices: Vec<[f64; 2]>, additive: bool) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                if let Some(y) = editor.y.clone() {
                    let x = editor.x.clone();
                    if additive {
                        editor.gate.all.retain(|clause| {
                            !matches!(clause, GateClause::Polygon { polygon } if polygon.x == x && polygon.y == y)
                        });
                    } else {
                        editor.gate.all.clear();
                    }
                    editor.gate.all.push(GateClause::Polygon {
                        polygon: PolygonGate { x, y, vertices },
                    });
                }
            }
        });
        self.schedule_gate_plot();
    }

    fn remove_gate_clause(self, index: usize) {
        self.gate_editor.update(|editor| {
            if let Some(editor) = editor {
                if index < editor.gate.all.len() {
                    editor.gate.all.remove(index);
                }
            }
        });
        self.schedule_gate_plot();
    }

    fn centre_object(self, centroid: [f64; 3]) {
        self.set_focus(centroid);
        if self.uses_plane_tile_cache() {
            self.tile_generation
                .update(|value| *value = value.wrapping_add(1));
        }
    }

    fn select_and_centre_object(self, name: String, id: u64, centroid: [f64; 3]) {
        self.centre_object(centroid);
        self.inspect_object_id(name, id);
    }

    fn inspect_object_id(self, name: String, id: u64) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = object_item_url(&self.origin.get_untracked(), &dataset, &name, id);
        spawn_local(async move {
            match get_json::<serde_json::Value>(&url).await {
                Ok(item) => self.store_selected_object(&name, item),
                Err(message) => self.fail(format!("object inspection: {message}")),
            }
        });
    }

    /// Keep object selection in one place so every selection route updates the slice highlight
    /// and, when requested, the isolated 3D overlay from the same typed identity.
    fn store_selected_object(self, name: &str, item: serde_json::Value) {
        let isolate = self
            .object_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .is_some_and(|layer| layer.isolate_selected_3d);
        self.object_layers.update(|layers| {
            for layer in layers {
                if layer.summary.name == name {
                    layer.selected = Some(item.clone());
                } else {
                    layer.selected = None;
                    layer.isolate_selected_3d = false;
                }
            }
        });
        if let Some(id) = self
            .object_layers
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(selected_object_id)
        {
            self.status.set(format!("Selected {name} · ID {id}"));
            // A segmentation result can expose both a label image and its measurement table.
            // Their declared identity contract means selecting either representation selects the
            // same biological object; keep the mask editor and 3D mask highlight in sync.
            if let Some(label) = self
                .segmentations
                .get_untracked()
                .into_iter()
                .find(|result| result.reviewable && result.objects.as_deref() == Some(name))
                .and_then(|result| result.label)
            {
                self.select_proof_segment(label, id);
            }
        }
        if isolate {
            self.object_marker_cache.set_value(None);
            self.request_volume();
        }
    }

    fn load_plane_objects(self, plane: Plane, bounds: [f64; 6]) {
        self.last_plane_object_bounds
            .update_value(|stored| *stored.get_mut(plane) = Some(bounds));
        self.load_trails(plane, bounds);
        for name in self
            .object_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
            .map(|layer| layer.summary.name)
        {
            self.load_object_layer(name, bounds, 140, plane);
        }
        // 3D markers cover the whole dataset, independent of the triggering 2D viewport.
        let key = format!(
            "{}#{}",
            serde_json::to_string(&self.object_overlay_requests()).unwrap_or_default(),
            self.feature_generation.get_untracked()
        );
        if self.last_overlay_key.get_value() != key {
            self.last_overlay_key.set_value(key);
            self.request_volume();
        }
    }

    fn reload_object_layer(self, name: String) {
        // A review edit changes which objects the 3D markers show as well.
        self.object_marker_cache.set_value(None);
        self.request_volume();
        for (plane, bounds) in self.last_plane_object_bounds.get_value().iter() {
            if let Some(bounds) = *bounds {
                self.load_object_layer(name.clone(), bounds, 0, plane);
            }
        }
    }

    fn load_object_layer(self, name: String, bounds: [f64; 6], delay_ms: u32, plane: Plane) {
        let (Some(dataset), origin, Some(layer)) = (
            self.dataset.get_untracked(),
            self.origin.get_untracked(),
            self.object_layers
                .get_untracked()
                .into_iter()
                .find(|layer| layer.visible && layer.summary.name == name),
        ) else {
            return;
        };
        let generation_key = format!("{name}#{}", plane.route_token());
        let generation = self
            .object_query_generations
            .try_update_value(|generations| {
                let generation = generations.entry(generation_key.clone()).or_default();
                *generation = generation.wrapping_add(1);
                *generation
            });
        let gate = (layer.display_mode == ObjectDisplayMode::Gated)
            .then(|| self.gate_editor.get_untracked())
            .flatten()
            .filter(|editor| editor.object_name == name)
            .map(|editor| editor.gate);
        let url = objects_url(
            &origin,
            &dataset,
            &name,
            bounds,
            layer.display_mode == ObjectDisplayMode::Toggled,
            gate.as_ref(),
            layer
                .summary
                .timepoints
                .map(|_| self.timepoint.get_untracked()),
        );
        spawn_local(async move {
            if delay_ms > 0 {
                gloo_timers::future::TimeoutFuture::new(delay_ms).await;
            }
            let current = || {
                self.object_query_generations
                    .get_value()
                    .get(&generation_key)
                    .copied()
                    == generation
            };
            if !current() {
                return;
            }
            match get_json::<ObjectQueryResult>(&url).await {
                Ok(result) if current() => self.object_layers.update(|layers| {
                    if let Some(layer) = layers.iter_mut().find(|v| v.summary.name == name) {
                        *layer.plane_points.get_mut(plane) = result.points;
                        *layer.plane_totals.get_mut(plane) = result.total;
                        *layer.plane_too_dense.get_mut(plane) = result.too_dense;
                        *layer.plane_decimated.get_mut(plane) = result.decimated;
                    }
                }),
                Ok(_) => {}
                Err(message) if current() => self.fail(format!("objects {name}: {message}")),
                Err(_) => {}
            }
        });
    }

    fn inspect_features(
        self,
        xyz: [u32; 3],
        plane: Plane,
        at: [f64; 2],
        world_per_screen: f64,
        additive: bool,
    ) {
        let [x, y, z] = xyz;
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        if !additive {
            self.label_layers.update(|layers| {
                for layer in layers {
                    layer.selected = None;
                    layer.additional_selected.clear();
                }
            });
        }
        for layer in self
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|v| v.visible && label_supports_plane(v.summary.shape_xyz, plane))
        {
            let name = layer.summary.name.clone();
            let url = label_value_url(
                &origin,
                &dataset,
                &name,
                x,
                y,
                z,
                self.timepoint.get_untracked(),
            );
            spawn_local(async move {
                match get_json::<LabelInspection>(&url).await {
                    Ok(value) => {
                        if self.proof_click(&name, &value, xyz, additive) {
                            return;
                        }
                        self.select_track_from_label(&name, value.id);
                        let selected_id = value.id;
                        let is_active_proof_layer = self
                            .proof_layer()
                            .is_some_and(|layer| layer.summary.name == name);
                        let mut merge = None;
                        let mut selected_after = None;
                        self.label_layers.update(|layers| {
                            if let Some(layer) = layers.iter_mut().find(|v| v.summary.name == name)
                            {
                                // The merge tool consumes clicks on segments (not background).
                                if value.id != 0 {
                                    match layer.merge_pick {
                                        Some(MergePick::First) => {
                                            layer.merge_pick = Some(MergePick::Second(value.id))
                                        }
                                        Some(MergePick::Second(first)) if first != value.id => {
                                            layer.merge_pick = None;
                                            merge = Some((first, value.id));
                                        }
                                        _ => {}
                                    }
                                }
                                layer.select_inspection(value, additive);
                                selected_after = layer.selected.as_ref().map(|value| value.id);
                            }
                        });
                        if let Some((a, b)) = merge {
                            self.merge_segments(name.clone(), a, b);
                        }
                        if is_active_proof_layer && merge.is_none() && additive {
                            self.sync_proof_selection_target(&name, selected_after);
                            self.feature_generation.update(|v| *v = v.wrapping_add(1));
                            self.object_marker_cache.set_value(None);
                            self.request_volume();
                        } else if is_active_proof_layer && merge.is_none() {
                            // Ordinary label inspection and the Edit mask Select tool must feed
                            // the same selection state. This also fetches the fragment count and
                            // refreshes an enabled 3D highlight.
                            self.select_proof_segment(name.clone(), selected_id);
                        } else {
                            self.feature_generation.update(|v| *v = v.wrapping_add(1));
                            if self.label_layers.get_untracked().iter().any(|layer| {
                                layer.summary.name == name && layer.highlight_selected_3d
                            }) {
                                self.object_marker_cache.set_value(None);
                                self.request_volume();
                            }
                        }
                    }
                    Err(message) => self.fail(format!("label inspection: {message}")),
                }
            });
        }
        let mut nearest = None::<(f64, String, usize)>;
        for layer in self
            .object_layers
            .get_untracked()
            .into_iter()
            .filter(|v| v.visible)
        {
            let points = layer.plane_points.get(plane);
            let (h_axis, v_axis, _) = plane.axes();
            for point in points {
                let coordinates = [point.x, point.y, point.z];
                let distance = (coordinates[h_axis] - at[0]).hypot(coordinates[v_axis] - at[1]);
                if distance <= layer.size * world_per_screen
                    && nearest.as_ref().is_none_or(|v| distance < v.0)
                {
                    nearest = Some((distance, layer.summary.name.clone(), point.row));
                }
            }
        }
        if let Some((_, name, row)) = nearest {
            let url = object_row_url(&origin, &dataset, &name, row);
            spawn_local(async move {
                match get_json::<serde_json::Value>(&url).await {
                    Ok(value) => {
                        self.select_track_from_object(&name, &value);
                        self.store_selected_object(&name, value);
                    }
                    Err(message) => self.fail(format!("object inspection: {message}")),
                }
            })
        }
    }

    fn inspect_hovered_labels(self, plane: Plane, xyz: [u32; 3]) {
        let [x, y, z] = xyz;
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let names = self
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && label_supports_plane(layer.summary.shape_xyz, plane))
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        let generation = self.label_hover_generation.get_value().wrapping_add(1);
        self.label_hover_generation.set_value(generation);
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(60).await;
            if self.label_hover_generation.get_value() != generation {
                return;
            }
            self.hovered_label_position.set(Some((plane, xyz)));
            for name in names {
                let url = label_value_url(
                    &origin,
                    &dataset,
                    &name,
                    x,
                    y,
                    z,
                    self.timepoint.get_untracked(),
                );
                spawn_local(async move {
                    let Ok(value) = get_json::<LabelInspection>(&url).await else {
                        if self.label_hover_generation.get_value() == generation {
                            self.hovered_labels
                                .update(|labels| labels.retain(|(layer, _)| layer != &name));
                        }
                        return;
                    };
                    if self.label_hover_generation.get_value() != generation {
                        return;
                    }
                    self.hovered_labels.update(|labels| {
                        labels.retain(|(layer, _)| layer != &name);
                        if value.id != 0 {
                            labels.push((name, value));
                            labels.sort_by(|a, b| a.0.cmp(&b.0));
                        }
                    });
                });
            }
        });
    }

    fn open_label_context(self, x: u32, y: u32, z: u32, client: [i32; 2]) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let segmentations = self.segmentations.get_untracked();
        for label in self
            .label_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
        {
            let has_map = label.summary.has_segment_map
                || label.segment_map.as_ref().is_some_and(|m| m.present);
            let objects = match segmentations
                .iter()
                .find(|result| result.label.as_deref() == Some(&label.summary.name))
            {
                Some(result) => result.objects.clone(),
                None if has_map => None,
                None => continue,
            };
            let label_name = label.summary.name.clone();
            let value_url = label_value_url(
                &origin,
                &dataset,
                &label.summary.name,
                x,
                y,
                z,
                self.timepoint.get_untracked(),
            );
            let item_origin = origin.clone();
            let item_dataset = dataset.clone();
            spawn_local(async move {
                let Ok(label) = get_json::<LabelInspection>(&value_url).await else {
                    return;
                };
                if label.id == 0 {
                    return;
                }
                let proof = has_map.then(|| ProofContext {
                    layer: label_name.clone(),
                    segment: label.id,
                    xyz: [x, y, z],
                });
                let Some(objects) = objects else {
                    let status_url =
                        label_review_item_url(&item_origin, &item_dataset, &label_name, label.id);
                    let toggled = get_json::<serde_json::Value>(&status_url)
                        .await
                        .ok()
                        .and_then(|value| value.get("toggled").and_then(|value| value.as_bool()))
                        .unwrap_or(true);
                    self.object_context_menu.set(Some(ObjectContextMenu {
                        client,
                        object_name: label_name,
                        id: label.id,
                        toggled,
                        centroid: [x as f64, y as f64, z as f64],
                        label_only: true,
                        proof: proof.clone(),
                    }));
                    return;
                };
                let url = object_item_url(&item_origin, &item_dataset, &objects, label.id);
                match get_json::<serde_json::Value>(&url).await {
                    Ok(item) => {
                        let centroid = [
                            item.get("x")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(x as f64),
                            item.get("y")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(y as f64),
                            item.get("z")
                                .and_then(|value| value.as_f64())
                                .unwrap_or(z as f64),
                        ];
                        let toggled = item
                            .get("toggled")
                            .and_then(|value| value.as_bool())
                            .unwrap_or(true);
                        self.object_context_menu.set(Some(ObjectContextMenu {
                            client,
                            object_name: objects.clone(),
                            id: label.id,
                            toggled,
                            centroid,
                            label_only: false,
                            proof: proof.clone(),
                        }));
                        self.store_selected_object(&objects, item);
                    }
                    Err(message) => self.fail(format!("label object inspection: {message}")),
                }
            });
        }
    }

    fn clear_hovered_labels(self) {
        self.label_hover_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.hovered_labels.set(Vec::new());
        self.hovered_label_position.set(None);
    }

    fn count_regions(self, label: String, objects: String) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let url = regions_url(&origin, &dataset, &label, &objects);
        spawn_local(async move {
            match get_json::<Vec<RegionCount>>(&url).await {
                Ok(rows) => self.region_counts.set(rows),
                Err(message) => self.fail(format!("region counts: {message}")),
            }
        })
    }

    fn refresh_annotations(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = annotation_layers_url(&self.origin.get_untracked(), &dataset);
        let annotation_dataset = dataset.clone();
        self.annotation_loading.set(true);
        self.annotation_loading_count.set(None);
        self.update_busy();
        spawn_local(async move {
            match get_json::<Vec<AnnotationLayer>>(&url).await {
                Ok(mut layers) => {
                    if self.dataset.get_untracked().as_ref() != Some(&annotation_dataset) {
                        return;
                    }
                    // A tab switch retains unsaved annotation layers in memory. Fresh server
                    // metadata may update clean layers, but must never replace a dirty local
                    // layer merely because its tab was inactive while this request ran.
                    let mut dirty = self
                        .annotation_layers
                        .get_untracked()
                        .into_iter()
                        .filter(|layer| layer.dirty)
                        .map(|layer| (layer.id, layer))
                        .collect::<HashMap<_, _>>();
                    for layer in &mut layers {
                        if let Some(local) = dirty.remove(&layer.id) {
                            *layer = local;
                        }
                    }
                    layers.extend(dirty.into_values());
                    let annotation_count = layers.iter().map(|layer| layer.annotations.len()).sum();
                    let has_annotations = layers
                        .iter()
                        .any(|layer| layer.visible && !layer.annotations.is_empty());
                    let active = self.annotation_layer.get_untracked();
                    if let Some(id) = active {
                        let current = self.current_annotation_style();
                        self.annotation_styles.update_value(|styles| {
                            styles.insert(id, current);
                        });
                    }
                    let color_keys = layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let defaults = assign_distinct_colors(
                        color_keys.iter().map(String::as_str),
                        self.reserved_overlay_colors(),
                    );
                    self.annotation_styles.update_value(|styles| {
                        for (layer, key) in layers.iter().zip(&color_keys) {
                            styles
                                .entry(layer.id)
                                .or_insert_with(|| AnnotationViewStyle {
                                    class_color: defaults[key],
                                    ..AnnotationViewStyle::default()
                                });
                        }
                    });
                    self.select_annotation_layer(
                        active
                            .filter(|id| layers.iter().any(|layer| layer.id == *id))
                            .or_else(|| layers.first().map(|layer| layer.id)),
                    );
                    self.annotation_layers.set(layers);
                    self.annotation_loading_count.set(Some(annotation_count));
                    if has_annotations
                        && self
                            .voxel_shape
                            .get_untracked()
                            .is_some_and(|shape| shape[2] > 1)
                    {
                        self.request_volume();
                    }
                    request_animation_frame(move || {
                        request_animation_frame(move || {
                            if self.dataset.get_untracked().as_ref() == Some(&annotation_dataset) {
                                self.annotation_loading.set(false);
                                self.annotation_loading_count.set(None);
                                self.update_busy();
                            }
                        })
                    });
                }
                Err(message) => {
                    if self.dataset.get_untracked().as_ref() == Some(&annotation_dataset) {
                        self.annotation_loading.set(false);
                        self.annotation_loading_count.set(None);
                        self.update_busy();
                        self.fail(message);
                    }
                }
            }
        });
        let tables_url = annotation_roi_tables_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            if let Ok(tables) = get_json::<Vec<RoiTableSummary>>(&tables_url).await {
                self.annotation_roi_tables.set(tables);
            }
        });
    }

    fn set_annotation_layer(self, updated: AnnotationLayer) {
        self.annotation_layers.update(|layers| {
            if let Some(existing) = layers.iter_mut().find(|layer| layer.id == updated.id) {
                *existing = updated;
            } else {
                layers.push(updated);
            }
        });
    }

    /// Colours already carrying meaning in the current dataset. New analysis overlays are
    /// allocated around these rather than starting from a fixed yellow or cyan.
    fn reserved_overlay_colors(self) -> Vec<[u8; 3]> {
        let mut colors = self
            .layers
            .get_untracked()
            .into_iter()
            .flat_map(|layer| layer.channels)
            .map(|channel| channel.color_srgb)
            .collect::<Vec<_>>();
        colors.extend(
            self.object_layers
                .get_untracked()
                .into_iter()
                .map(|layer| layer.color),
        );
        colors.extend(
            self.annotation_styles
                .get_value()
                .values()
                .map(|style| style.class_color),
        );
        colors
    }

    fn active_annotations(self) -> Vec<Annotation> {
        let id = self.annotation_layer.get_untracked();
        self.annotation_layers
            .get_untracked()
            .into_iter()
            .find(|layer| Some(layer.id) == id)
            .map(|layer| layer.annotations)
            .unwrap_or_default()
    }

    fn current_annotation_style(self) -> AnnotationViewStyle {
        AnnotationViewStyle {
            class: self.annotation_class.get(),
            class_color: self.annotation_class_color.get(),
            object_type: self.annotation_object_type.get(),
            stroke_width: self.annotation_stroke_width.get(),
            dense_region: self.annotation_dense_region.get(),
            filter: self.annotation_filter.get(),
            world_radius: self.annotation_world_radius.get(),
            radius: self.annotation_radius.get(),
            class_radii: self.annotation_class_radii.get(),
            filled: self.annotation_filled.get(),
            color_by_class: self.annotation_color_by_class.get(),
            opacity: self.annotation_opacity.get(),
            point_size: self.annotation_point_size.get(),
            slab: self.annotation_slab.get(),
        }
    }

    fn select_annotation_layer(self, next: Option<u64>) {
        let previous = self.annotation_layer.get_untracked();
        if previous == next {
            return;
        }
        if let Some(id) = previous {
            let style = self.current_annotation_style();
            self.annotation_styles.update_value(|styles| {
                styles.insert(id, style);
            });
        }
        let style = next
            .and_then(|id| self.annotation_styles.get_value().get(&id).cloned())
            .unwrap_or_default();
        self.annotation_class.set(style.class);
        self.annotation_class_color.set(style.class_color);
        self.annotation_object_type.set(style.object_type);
        self.annotation_stroke_width.set(style.stroke_width);
        self.annotation_dense_region.set(style.dense_region);
        self.annotation_filter.set(style.filter);
        self.annotation_world_radius.set(style.world_radius);
        self.annotation_radius.set(style.radius);
        self.annotation_class_radii.set(style.class_radii);
        self.annotation_filled.set(style.filled);
        self.annotation_color_by_class.set(style.color_by_class);
        self.annotation_opacity.set(style.opacity);
        self.annotation_point_size.set(style.point_size);
        self.annotation_slab.set(style.slab);
        self.annotation_layer.set(next);
        self.selected_annotation.set(None);
    }

    fn edit_selected_annotation(self, edit: impl FnOnce(&mut Annotation)) {
        let Some(id) = self.selected_annotation.get_untracked() else {
            return;
        };
        let Some(mut annotation) = self
            .active_annotations()
            .into_iter()
            .find(|item| item.id == id)
        else {
            return;
        };
        edit(&mut annotation);
        self.remember_annotations();
        self.update_annotation(annotation);
    }

    fn remember_annotations(self) {
        let Some(layer) = self.annotation_layer.get_untracked() else {
            return;
        };
        let rows = self.active_annotations();
        self.annotation_undo.update_value(|history| {
            history.push((layer, rows));
            if history.len() > 50 {
                history.remove(0);
            }
        });
    }

    fn undo_annotations(self) {
        let Some((layer, rows)) = self.annotation_undo.get_value().last().cloned() else {
            return;
        };
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = format!(
            "{}/state",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match put_json::<AnnotationLayer, _>(&url, &rows).await {
                Ok(updated) => {
                    self.annotation_undo.update_value(|history| {
                        history.pop();
                    });
                    self.select_annotation_layer(Some(layer));
                    self.set_annotation_layer(updated);
                    self.selected_annotation.set(None);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn finish_annotation_draft(self) {
        let points = self.annotation_draft.get_untracked();
        self.annotation_draft.set(Vec::new());
        let tool = self.annotation_tool.get_untracked();
        let Some((geometry, is_ellipse)) = annotation_geometry(tool, &points) else {
            return;
        };
        let plane = self.annotation_draft_plane.get_untracked();
        let cut = self.crosshair.get_untracked()[plane.axes().2] as i32;
        self.add_annotation(Annotation {
            geometry,
            is_ellipse,
            plane: AnnotationPlane::at(cut, self.timepoint.get_untracked() as i32),
            orthogonal_plane: plane,
            ..Annotation::default()
        });
    }

    fn request_line_profile(self, plane: Plane, line: [[f64; 2]; 2], level: u32) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.layers.get_untracked().into_iter().next(),
        ) else {
            return;
        };
        if self
            .voxel_shape
            .get_untracked()
            .is_some_and(|shape| shape[2] == 1)
            && self.pane_preset.get_untracked() != PanePreset::TwoDProfile
        {
            self.previous_preset
                .set_value(Some(self.pane_preset.get_untracked()));
            self.set_pane_preset(PanePreset::TwoDProfile);
        }
        let channels = layer
            .channels
            .iter()
            .filter(|channel| channel.enabled)
            .map(|channel| channel.source_index)
            .collect::<Vec<_>>();
        if channels.is_empty() {
            self.line_profile.set(Some(LineProfileView {
                plane,
                line,
                level,
                response: None,
                loading: false,
                error: Some("No enabled image channels to sample".into()),
            }));
            return;
        }
        let generation = self.profile_generation.get_value().wrapping_add(1);
        self.profile_generation.set_value(generation);
        self.line_profile.set(Some(LineProfileView {
            plane,
            line,
            level,
            response: None,
            loading: true,
            error: None,
        }));
        let url = plane_profile_url(
            &self.origin.get_untracked(),
            &dataset,
            plane,
            level,
            line[0],
            line[1],
            self.focus.get_untracked()[plane.axes().2],
            &channels,
        );
        spawn_local(async move {
            let result = get_json::<LineProfileResponse>(&url).await;
            if self.profile_generation.get_value() != generation {
                return;
            }
            self.line_profile.update(|profile| {
                let Some(profile) = profile else { return };
                profile.loading = false;
                match result {
                    Ok(response) => profile.response = Some(response),
                    Err(message) => profile.error = Some(message),
                }
            });
        });
    }

    fn close_line_profile(self) {
        self.line_profile.set(None);
        self.annotation_draft.set(Vec::new());
        if self.pane_preset.get_untracked() == PanePreset::TwoDProfile {
            self.set_pane_preset(
                self.previous_preset
                    .get_value()
                    .unwrap_or(PanePreset::TwoDReview),
            );
            self.previous_preset.set_value(None);
        }
    }

    fn refresh_line_profile(self) {
        if let Some(profile) = self.line_profile.get_untracked() {
            self.request_line_profile(profile.plane, profile.line, profile.level);
        }
    }

    fn create_annotation_layer(self, name: String) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = annotation_layers_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            match post_json::<AnnotationLayer, _>(&url, &serde_json::json!({"name": name})).await {
                Ok(layer) => {
                    let key = format!("{}:{}", layer.id, layer.name);
                    let color = assign_distinct_colors(
                        std::iter::once(key.as_str()),
                        self.reserved_overlay_colors(),
                    )[&key];
                    self.annotation_styles.update_value(|styles| {
                        styles.insert(
                            layer.id,
                            AnnotationViewStyle {
                                class_color: color,
                                ..AnnotationViewStyle::default()
                            },
                        );
                    });
                    self.select_annotation_layer(Some(layer.id));
                    self.set_annotation_layer(layer);
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn remove_annotation_layer(self) {
        let (Some(dataset), Some(id)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let layer = self
            .annotation_layers
            .get_untracked()
            .into_iter()
            .find(|layer| layer.id == id);
        if layer.as_ref().is_some_and(|layer| layer.dirty)
            && !window()
                .confirm_with_message(
                    "Unsaved annotations in this layer will be lost. Remove it from the session?",
                )
                .unwrap_or(false)
        {
            return;
        }
        let url = annotation_layer_url(&self.origin.get_untracked(), &dataset, id);
        spawn_local(async move {
            match delete_request(&url).await {
                Ok(()) => {
                    self.annotation_layers
                        .update(|layers| layers.retain(|layer| layer.id != id));
                    self.select_annotation_layer(
                        self.annotation_layers
                            .get_untracked()
                            .first()
                            .map(|layer| layer.id),
                    );
                    self.annotation_styles.update_value(|styles| {
                        styles.remove(&id);
                    });
                    self.selected_annotation.set(None);
                    self.annotation_undo
                        .update_value(|history| history.retain(|(layer, _)| *layer != id));
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn add_annotation(self, mut annotation: Annotation) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let origin = self.origin.get_untracked();
        let Some(layer_id) = self.annotation_layer.get_untracked() else {
            self.queued_annotations
                .update_value(|queue| queue.push(annotation));
            if self.annotation_create_inflight.get_value() {
                return;
            }
            self.annotation_create_inflight.set_value(true);
            spawn_local(async move {
                let url = annotation_layers_url(&origin, &dataset);
                let name = format!("manual_{}", js_sys::Date::now() as u64);
                match post_json::<AnnotationLayer, _>(&url, &serde_json::json!({"name": name}))
                    .await
                {
                    Ok(layer) => {
                        self.select_annotation_layer(Some(layer.id));
                        self.set_annotation_layer(layer);
                        let queued = self.queued_annotations.get_value();
                        self.queued_annotations.set_value(Vec::new());
                        for item in queued {
                            self.add_annotation(item);
                        }
                    }
                    Err(message) => self.fail(message),
                }
                self.annotation_create_inflight.set_value(false);
            });
            return;
        };
        self.remember_annotations();
        spawn_local(async move {
            let id = layer_id;
            annotation.label = self.annotation_class.get_untracked();
            annotation.object_type = self.annotation_object_type.get_untracked();
            annotation.dense_region = self.annotation_dense_region.get_untracked()
                && matches!(
                    &annotation.geometry,
                    Geometry::Polygon(_) | Geometry::MultiPolygon(_)
                );
            if matches!(
                &annotation.geometry,
                Geometry::LineString(_) | Geometry::MultiLineString(_)
            ) {
                annotation.stroke_width = self.annotation_stroke_width.get_untracked();
            }
            let url = annotation_layer_url(&origin, &dataset, id);
            match post_json::<Annotation, _>(&url, &annotation).await {
                Ok(stored) => {
                    self.annotation_layers.update(|layers| {
                        if let Some(layer) = layers.iter_mut().find(|layer| layer.id == id) {
                            layer.annotations.push(stored.clone());
                            layer.dirty = true;
                        }
                    });
                    self.selected_annotation.set(Some(stored.id));
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn update_annotation(self, annotation: Annotation) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/{}",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer),
            annotation.id
        );
        spawn_local(async move {
            match put_json::<Annotation, _>(&url, &annotation).await {
                Ok(stored) => {
                    self.annotation_layers.update(|layers| {
                        if let Some(layer) = layers.iter_mut().find(|item| item.id == layer) {
                            if let Some(item) = layer
                                .annotations
                                .iter_mut()
                                .find(|item| item.id == stored.id)
                            {
                                *item = stored;
                            }
                            layer.dirty = true;
                        }
                    });
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn delete_annotation(self, id: u64) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/{id}",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        self.remember_annotations();
        spawn_local(async move {
            match delete_request(&url).await {
                Ok(()) => {
                    self.annotation_layers.update(|layers| {
                        if let Some(layer) = layers.iter_mut().find(|item| item.id == layer) {
                            layer.annotations.retain(|item| item.id != id);
                            layer.dirty = true;
                        }
                    });
                    self.selected_annotation.set(None);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn save_annotations(self) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let Some(target) = self
            .annotation_layers
            .get_untracked()
            .into_iter()
            .find(|item| item.id == layer)
            .map(|item| item.save_target)
        else {
            return;
        };
        let url = format!(
            "{}/save-to",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match post_json::<AnnotationSaveReport, _>(&url, &serde_json::json!({"target": target}))
                .await
            {
                Ok(report) => {
                    self.annotation_layers.update(|layers| {
                        if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                            item.dirty = false;
                        }
                    });
                    self.status.set(format!(
                        "Saved {} annotations as {} to {}{}",
                        report.rows,
                        report.format,
                        report.target,
                        if report.flattened > 0 {
                            format!("; {} shapes reduced to boxes", report.flattened)
                        } else {
                            String::new()
                        }
                    ));
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn set_annotation_visibility(self, visible: bool) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/visibility",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match put_json::<AnnotationLayer, _>(&url, &serde_json::json!({"visible": visible}))
                .await
            {
                Ok(updated) => {
                    self.set_annotation_layer(updated);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn save_annotation_roi(self) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/save-roi",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        spawn_local(async move {
            match post_json::<RoiSaveReport, _>(&url, &serde_json::json!({})).await {
                Ok(report) => {
                    self.status.set(format!(
                        "ROI table saved to {}; {} shapes reduced to boxes",
                        report.target, report.flattened
                    ));
                    self.refresh_annotations();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn import_annotation_roi(self, name: String) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = annotation_roi_import_url(&self.origin.get_untracked(), &dataset, &name);
        spawn_local(async move {
            match post_json::<AnnotationLayer, _>(&url, &serde_json::json!({})).await {
                Ok(layer) => {
                    self.select_annotation_layer(Some(layer.id));
                    self.set_annotation_layer(layer);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn import_annotations(self, text: String) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/geojson",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer)
        );
        self.remember_annotations();
        spawn_local(async move {
            match put_geojson(&url, text).await {
                Ok(updated) => {
                    self.set_annotation_layer(updated);
                    self.selected_annotation.set(None);
                    self.error.set(None);
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn annotation_action(self, suffix: String) {
        let (Some(dataset), Some(layer)) = (
            self.dataset.get_untracked(),
            self.annotation_layer.get_untracked(),
        ) else {
            return;
        };
        let url = format!(
            "{}/{}",
            annotation_layer_url(&self.origin.get_untracked(), &dataset, layer),
            suffix
        );
        self.remember_annotations();
        spawn_local(async move {
            match post_empty(&url).await {
                Ok(()) => {
                    self.refresh_annotations();
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    fn refresh_settings(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = settings_url(&self.origin.get_untracked(), &dataset);
        spawn_local(async move {
            match get_json::<SceneSettings>(&url).await {
                Ok(settings) => {
                    if self.dataset.get_untracked().as_ref() == Some(&dataset) {
                        self.depth_scale.set(settings.depth_scale);
                        self.timepoint.set(settings.timepoint);
                        self.timepoint_count.set(settings.timepoint_count.max(1));
                    }
                }
                Err(message) => {
                    if self.dataset.get_untracked().as_ref() == Some(&dataset) {
                        self.fail(message);
                    }
                }
            }
        });
    }

    /// The see-through depth: shown at once, sent latest-only, then the volume follows.
    pub fn set_depth_scale(self, scale: f32) {
        self.depth_scale.set(scale);
        self.queue_settings();
    }

    pub fn set_timepoint(self, timepoint: u32) {
        let timepoint = timepoint.min(self.timepoint_count.get_untracked().saturating_sub(1));
        if timepoint == self.timepoint.get_untracked() {
            return;
        }
        self.timepoint.set(timepoint);
        self.tile_generation
            .update(|generation| *generation = generation.wrapping_add(1));
        self.chunk_cache.set_value(None);
        self.close_line_profile();
        self.profile_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.queue_settings();
        self.reload_timed_objects();
        self.on_tracking_timepoint();
    }

    /// Re-query every visible timed object layer for the current timepoint, in the XY, XZ and
    /// YZ panes, and the 3D markers.
    fn reload_timed_objects(self) {
        let timed = self
            .object_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible && layer.summary.timepoints.is_some())
            .map(|layer| layer.summary.name)
            .collect::<Vec<_>>();
        if timed.is_empty() {
            return;
        }
        for (plane, bounds) in self.last_plane_object_bounds.get_value().iter() {
            if let Some(bounds) = *bounds {
                for name in &timed {
                    self.load_object_layer(name.clone(), bounds, 0, plane);
                }
            }
        }
    }

    fn current_settings(self) -> SceneSettings {
        SceneSettings {
            depth_scale: self.depth_scale.get_untracked(),
            timepoint: self.timepoint.get_untracked(),
            timepoint_count: self.timepoint_count.get_untracked(),
        }
    }

    fn queue_settings(self) {
        let settings = self.current_settings();
        if self.settings_inflight.get_value() {
            self.settings_dirty.set_value(Some(settings));
            return;
        }
        self.post_settings(settings);
    }

    fn post_settings(self, wanted: SceneSettings) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = settings_url(&self.origin.get_untracked(), &dataset);
        self.settings_inflight.set_value(true);
        self.update_busy();
        spawn_local(async move {
            match post_json::<SceneSettings, _>(&url, &wanted).await {
                Ok(settings) => {
                    if self.settings_dirty.get_value().is_none() {
                        self.depth_scale.set(settings.depth_scale);
                        self.timepoint.set(settings.timepoint);
                        self.timepoint_count.set(settings.timepoint_count.max(1));
                    }
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
            self.settings_inflight.set_value(false);
            self.update_busy();
            if let Some(next) = self.settings_dirty.get_value() {
                self.settings_dirty.set_value(None);
                self.post_settings(next);
            } else {
                self.ortho_dirty.set_value(false);
                self.request_orthogonal();
                self.request_volume();
                self.refresh_line_profile();
            }
        });
    }

    fn open_socket(self) {
        let generation = self.socket_generation.get_value().wrapping_add(1);
        self.socket_generation.set_value(generation);
        let url = frames_socket_url(&self.origin.get());
        let ws = match web_sys::WebSocket::new(&url) {
            Ok(ws) => ws,
            Err(error) => return self.fail(format!("frame socket {url}: {error:?}")),
        };
        let socket = Rc::new(RefCell::new(Socket {
            ws: ws.clone(),
            open: false,
            queued: Vec::new(),
            _closures: Vec::new(),
        }));
        let mut closures = Vec::new();

        let on_open = {
            let socket = socket.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
                if self.socket_generation.get_value() != generation {
                    return;
                }
                let queued: Vec<String> = {
                    let mut inner = socket.borrow_mut();
                    inner.open = true;
                    std::mem::take(&mut inner.queued)
                };
                for text in queued {
                    let _ = socket.borrow().ws.send_with_str(&text);
                }
            })
        };
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        closures.push(on_open);

        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            if self.socket_generation.get_value() != generation {
                return;
            }
            let Ok(event) = event.dyn_into::<web_sys::MessageEvent>() else {
                return;
            };
            let Some(text) = event.data().as_string() else {
                return;
            };
            match serde_json::from_str::<SocketReply>(&text) {
                Ok(reply) => self.handle_reply(reply),
                Err(error) => self.fail(format!("frame socket sent invalid JSON: {error}")),
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        closures.push(on_message);

        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.socket_generation.get_value() != generation {
                return;
            }
            self.socket.set_value(None);
            self.volume_inflight.set_value(None);
            self.ortho_pending.set_value(None);
            self.update_busy();
            if self.dataset.get_untracked().is_none() {
                return;
            }
            self.status.set("Frame socket closed; reconnecting…".into());
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(750).await;
                if self.socket_generation.get_value() == generation
                    && self.dataset.get_untracked().is_some()
                {
                    self.open_socket();
                    self.request_orthogonal();
                    self.request_volume();
                }
            });
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        closures.push(on_close);

        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.socket_generation.get_value() == generation
                && self.dataset.get_untracked().is_some()
            {
                self.status.set("Frame socket error; reconnecting…".into());
            }
        });
        ws.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        closures.push(on_error);

        socket.borrow_mut()._closures = closures;
        self.socket.set_value(Some(socket));
    }

    fn socket_send(self, text: String) {
        let Some(socket) = self.socket.get_value() else {
            return;
        };
        let mut inner = socket.borrow_mut();
        if inner.open {
            if let Err(error) = inner.ws.send_with_str(&text) {
                drop(inner);
                self.fail(format!("frame socket send: {error:?}"));
            }
        } else {
            inner.queued.push(text);
        }
    }

    fn next_request_id(self) -> u64 {
        let id = self.next_request.get_value();
        self.next_request.set_value(id + 1);
        id
    }

    /// The three slices at the visible slice pane's physical size, for the current crosshair.
    /// Nothing is requested while no slice pane is on screen.
    pub fn request_orthogonal(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let mode = self.view_mode.get_untracked();
        if self.uses_plane_tile_cache() && self.slices.get_untracked().is_some() {
            self.ortho_dirty.set_value(false);
            return;
        }
        let zooms = self.zoom_2d.get_untracked();
        let Some((plane, _)) = zooms
            .iter()
            .filter(|(plane, _)| mode.shows_plane(*plane))
            .max_by(|(_, left), (_, right)| left.total_cmp(right))
        else {
            return;
        };
        let zoom_values = [zooms.xy, zooms.xz, zooms.yz];
        if self.ortho_pending.get_value().is_some() {
            self.ortho_dirty.set_value(true);
            return;
        }
        let (width, height) = self
            .ortho_panes
            .get(plane)
            .get_untracked()
            .map(|pane| physical_size(&pane))
            .unwrap_or((256, 256));
        let navigation_seeded = self.navigation_seeded.get_value();
        let crosshair = navigation_seeded.then(|| self.crosshair.get_untracked());
        let focus_xyz = navigation_seeded.then(|| {
            normalized_focus_xyz(
                self.focus.get_untracked(),
                self.voxel_shape
                    .get_untracked()
                    .expect("seeded navigation has a dataset shape"),
            )
        });
        let request_id = self.next_request_id();
        self.ortho_pending.set_value(Some(PendingOrthogonalRequest {
            request_id,
            capture: OrthogonalCapture {
                focus_xyz: self.focus.get_untracked(),
                zooms: zoom_values,
                pane_size: [width, height],
                crosshair_xyz: self.crosshair.get_untracked(),
                timepoint: self.timepoint.get_untracked(),
                tile_generation: self.tile_generation.get_untracked(),
                navigation_seeded,
            },
        }));
        self.ortho_dirty.set_value(false);
        self.update_busy();
        let request = FrameRequest {
            dataset,
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom: *zooms.get(plane) as f32,
            focus_xyz,
            orientation: None,
            request_id,
            view: RenderView::Orthogonal,
            x: crosshair.map(|c| c[0]),
            y: crosshair.map(|c| c[1]),
            z: crosshair.map(|c| c[2]),
            slice_axis: plane.axes().2 as u32,
            slice_zooms: Some(zoom_values),
            object_overlays: Vec::new(),
            selected_label_overlays: Vec::new(),
            movie_scene: self.frame_movie_scene(),
        };
        self.socket_send(serde_json::to_string(&request).expect("FrameRequest serializes"));
    }

    /// The volume frame for the current camera: from the server over the socket, or rendered
    /// here from the server's scene packet.
    pub fn request_volume(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        if !self.view_mode.get_untracked().shows_volume() {
            return;
        }
        // The server's storage assessment already says no route can draw this; trying the
        // browser, then each server route, only takes minutes to fail.
        let unrenderable = self
            .image_volume_visible
            .get_untracked()
            .then(|| {
                self.layers
                    .get_untracked()
                    .iter()
                    .filter(|layer| layer.visible)
                    .find_map(|layer| layer.storage.as_ref()?.three_d_error.clone())
            })
            .flatten();
        if self.volume_unrenderable.get_untracked() != unrenderable {
            self.volume_unrenderable.set(unrenderable.clone());
        }
        if unrenderable.is_some() {
            return;
        }
        if self.renderer.get_untracked() == Renderer::Browser {
            return self.render_in_browser(dataset);
        }
        if self.volume_inflight.get_value().is_some() {
            self.volume_dirty.set_value(true);
            return;
        }
        let (width, height) = self
            .volume_pane
            .get_untracked()
            .map(|pane| {
                let size = physical_size(&pane);
                let size = self.movie.get_untracked().map_or(size, |movie| {
                    fit_size_to_aspect(
                        size,
                        movie.default_render.width,
                        movie.default_render.height,
                    )
                });
                preview_size(size, self.volume_preview.get_value())
            })
            .unwrap_or((256, 256));
        let camera = self.camera.get_untracked();
        let focus_xyz = self
            .voxel_shape
            .get_untracked()
            .map(|shape| normalized_focus_xyz(self.focus.get_untracked(), shape));
        let request_id = self.next_request_id();
        self.volume_inflight.set_value(Some(request_id));
        self.volume_dirty.set_value(false);
        self.update_busy();
        let request = FrameRequest {
            dataset,
            width,
            height,
            orbit_x: 0,
            orbit_y: 0,
            zoom: camera.zoom,
            focus_xyz,
            orientation: Some(camera.orientation),
            request_id,
            view: RenderView::Volume,
            x: None,
            y: None,
            z: None,
            slice_axis: 2,
            slice_zooms: None,
            object_overlays: self.object_overlay_requests(),
            selected_label_overlays: self.selected_label_overlay_requests(),
            movie_scene: self.frame_volume_scene(),
        };
        self.socket_send(serde_json::to_string(&request).expect("FrameRequest serializes"));
    }

    /// The 3D object overlays: every visible object layer over the whole dataset extent (the
    /// server decimates above the marker budget), with the layer's colour, size and filters.
    fn object_overlay_requests(self) -> Vec<ObjectOverlayRequest> {
        let shape = self.voxel_shape.get_untracked().unwrap_or([1; 3]);
        // Objects may sit on the outer voxel faces (or slightly beyond, for physical tables);
        // a margin keeps them in.
        let extent = [
            -1.0,
            shape[0] as f64 + 1.0,
            -1.0,
            shape[1] as f64 + 1.0,
            -1.0,
            shape[2] as f64 + 1.0,
        ];
        let pixel_ratio = window().device_pixel_ratio().max(0.5) as f32;
        let editor = self.gate_editor.get_untracked();
        let layers = self.object_layers.get_untracked();
        let isolated = layers.iter().find_map(|layer| {
            (layer.visible && layer.isolate_selected_3d)
                .then(|| selected_object_id(layer).map(|id| (layer.summary.name.clone(), id)))
                .flatten()
        });
        layers
            .into_iter()
            .filter(|layer| layer.visible)
            .filter(|layer| {
                isolated
                    .as_ref()
                    .is_none_or(|(name, _)| layer.summary.name == *name)
            })
            .map(|layer| {
                let selected_id = isolated
                    .as_ref()
                    .filter(|(name, _)| *name == layer.summary.name)
                    .map(|(_, id)| *id);
                let mut gate = GateDefinition::default();
                for (index, range) in layer.filters.iter().enumerate() {
                    if let (Some([min, max]), Some(column)) =
                        (range, layer.summary.columns.get(index))
                    {
                        gate.all.push(GateClause::Range {
                            range: RangeGate {
                                column: column.name.clone(),
                                min: *min,
                                max: *max,
                            },
                        });
                    }
                }
                if layer.display_mode == ObjectDisplayMode::Gated {
                    if let Some(current) = editor
                        .as_ref()
                        .filter(|editor| editor.object_name == layer.summary.name)
                    {
                        gate.all.extend(current.gate.all.clone());
                    }
                }
                ObjectOverlayRequest {
                    t: layer
                        .summary
                        .timepoints
                        .map(|_| self.timepoint.get_untracked()),
                    name: layer.summary.name.clone(),
                    color: layer.color,
                    opacity: layer.opacity.clamp(0.0, 1.0) as f32,
                    bounds: extent,
                    size_by: layer.size_by,
                    radius_pixels: Some(layer.size as f32 * 0.5 * pixel_ratio),
                    toggled_only: layer.display_mode == ObjectDisplayMode::Toggled,
                    selected_id,
                    gate: (!gate.all.is_empty())
                        .then(|| serde_json::to_string(&gate).expect("gate serializes")),
                    categorical: layer.categorical && layer.color_by.is_some(),
                    trails: selected_id
                        .is_none()
                        .then(|| {
                            layer
                                .summary
                                .timepoints
                                .and_then(|_| self.trail_overlay(&layer.summary.name, pixel_ratio))
                        })
                        .flatten(),
                    color_by: layer.color_by,
                    color_range: layer.color_by.and_then(|column| {
                        layer
                            .summary
                            .columns
                            .get(column)
                            .and_then(|metadata| metadata.range)
                    }),
                }
            })
            .collect()
    }

    fn selected_label_overlay_requests(self) -> Vec<SelectedLabel3dRequest> {
        let mut requests = Vec::new();
        for layer in self.label_layers.get_untracked() {
            if layer.highlight_selected_3d {
                let selections = layer
                    .selections()
                    .filter(|selected| selected.id != 0)
                    .map(|selected| newvolim_protocol::SelectedLabel3dSelection {
                        id: selected.id,
                        entity: selected.display_entity.clone(),
                        color: layer.selected_3d_color,
                        identity_generation: Session::selection_generation(&layer, selected),
                    })
                    .collect::<Vec<_>>();
                if !selections.is_empty() {
                    requests.push(SelectedLabel3dRequest {
                        name: layer.summary.name.clone(),
                        all: false,
                        selections,
                        color_domain: layer.color_domain.clone(),
                        shaded: layer.shade_selected_3d,
                        opacity: 220.0 / 255.0,
                        surface_only: layer.selected_surface_only,
                        exclude_volume_boundary: layer.selected_surface_excludes_volume_boundary,
                        t: self.timepoint.get_untracked(),
                        segment_map_revision: layer
                            .segment_map
                            .as_ref()
                            .map(|status| status.revision),
                    });
                }
            }
            // The selected subset precedes the complete layer so equal-depth voxels retain the
            // selection style while the complete layer fills every other identity.
            if layer.show_all_3d {
                requests.push(SelectedLabel3dRequest {
                    name: layer.summary.name.clone(),
                    all: true,
                    selections: Vec::new(),
                    color_domain: layer.color_domain.clone(),
                    shaded: layer.shade_all_3d,
                    opacity: layer.opacity as f32,
                    surface_only: layer.all_3d_surface_only,
                    exclude_volume_boundary: layer.all_3d_excludes_volume_boundary,
                    t: self.timepoint.get_untracked(),
                    segment_map_revision: layer.segment_map.as_ref().map(|status| status.revision),
                });
            }
        }
        requests
    }

    fn render_in_browser(self, dataset: String) {
        if self.browser_busy.get_value() {
            self.browser_dirty.set_value(true);
            return;
        }
        let Some(canvas) = self.volume_canvas.get_untracked() else {
            return;
        };
        let (width, height) = self
            .volume_pane
            .get_untracked()
            .map(|pane| preview_size(physical_size(&pane), self.volume_preview.get_value()))
            .unwrap_or((256, 256));
        let camera = self.camera.get_untracked();
        let image_volume_visible = self.image_volume_visible.get_untracked();
        let focus_xyz = self
            .voxel_shape
            .get_untracked()
            .map(|shape| normalized_focus_xyz(self.focus.get_untracked(), shape));
        let origin = self.origin.get_untracked();
        self.browser_busy.set_value(true);
        self.browser_dirty.set_value(false);
        self.update_busy();
        spawn_local(async move {
            let canvas: web_sys::HtmlCanvasElement = canvas.clone();
            let outcome = self
                .browser_frame(
                    &origin,
                    &dataset,
                    &canvas,
                    width,
                    height,
                    camera,
                    focus_xyz,
                    image_volume_visible,
                )
                .await;
            self.browser_busy.set_value(false);
            self.update_busy();
            match outcome {
                Ok(summary) => {
                    self.error.set(None);
                    self.status.set(summary);
                    if self.browser_dirty.get_value() {
                        self.request_volume();
                    }
                }
                Err(message) if is_unrenderable_message(&message) => {
                    // The server's frames would fail the same way: show why, do not fall back.
                    self.volume_unrenderable
                        .set(Some(unrenderable_text(&message)));
                }
                Err(message) => {
                    // No WebGPU, or a failed pass: say so and go back to server frames rather
                    // than leave the 3D pane empty.
                    web_sys::console::error_1(&JsValue::from_str(&message));
                    self.notice.set(Some(format!(
                        "WebGPU render failed: {message}. Showing server frames."
                    )));
                    self.renderer.set(Renderer::Server);
                    self.request_volume();
                }
            }
        });
    }

    /// One frame by client-side residency: the plan and its locally expanded rays, then dispatch,
    /// read the misses, fetch only those chunks, and dispatch again until nothing is missed;
    /// a level whose working set exceeds the pages is replaced by a coarser one. The chunk
    /// cache survives into the next frame.
    async fn browser_frame(
        self,
        origin: &str,
        dataset: &str,
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        camera: Camera,
        focus_xyz: Option<[f32; 3]>,
        image_volume_visible: bool,
    ) -> Result<String, String> {
        use newvolim_residency::{ChunkCache, ClientResidency, ScenePlan, StepOutcome};
        install_shader()?;
        let excluded_channels = self
            .volume_channel_exclusions
            .get_untracked()
            .into_iter()
            .collect::<Vec<_>>();
        let plan: ScenePlan = get_json(&scene_plan_url(
            origin,
            dataset,
            width,
            height,
            0,
            0,
            camera.zoom,
            Some(camera.orientation),
            focus_xyz,
            &excluded_channels,
            None,
        ))
        .await?;
        // Every image layer hidden: the plan carries only the camera. Draw the overlays on an
        // empty frame of the same geometry.
        if !image_volume_visible || plan.layers.is_empty() {
            let (rgba, depths) = newvolim_residency::points::empty_frame(width, height);
            let drawn = self
                .composite_browser_overlays(
                    origin, dataset, canvas, width, height, camera, focus_xyz, &plan, rgba, depths,
                )
                .await?;
            return Ok(format!("Image volume hidden · overlays only{drawn}"));
        }
        let mut ray_words = newvolim_residency::ray_words_for_plan(&plan)?;
        let cache = self
            .chunk_cache
            .get_value()
            .unwrap_or_else(|| ChunkCache::new(CHUNK_CACHE_WORDS));
        self.chunk_cache.set_value(None);
        let mut client = ClientResidency::new(plan, &ray_words, cache)?;
        let (mut passes, mut fetched, mut coarsened) = (0_usize, 0_usize, 0_usize);
        let summary = loop {
            if passes > newvolim_residency::MAX_ITERATIONS + 8 {
                self.chunk_cache.set_value(Some(client.into_cache()));
                return Err("the residency loop did not converge".into());
            }
            let dispatch = client.dispatch()?;
            let (output, requests) = dispatch_on_gpu(&dispatch).await?;
            passes += 1;
            match client.absorb_requests(&requests)? {
                StepOutcome::Complete => {
                    let pixels = width as usize * height as usize;
                    let rgba: Vec<u8> = output
                        .iter()
                        .take(pixels)
                        .flat_map(|word| word.to_le_bytes())
                        .collect();
                    let depths: Vec<f32> = output
                        .get(pixels..pixels * 2)
                        .ok_or("scene output has no paired depth")?
                        .iter()
                        .map(|bits| f32::from_bits(*bits))
                        .collect();
                    let hits = depths.iter().filter(|depth| depth.is_finite()).count();
                    let plan = client.plan().clone();
                    let drawn = self
                        .composite_browser_overlays(
                            origin, dataset, canvas, width, height, camera, focus_xyz, &plan, rgba,
                            depths,
                        )
                        .await?;
                    let cache = client.cache();
                    break format!(
                        "Browser residency: levels {:?}, {passes} passes, {fetched} chunks fetched{}, {hits} of {pixels} pixels hit; cache {} chunks, {} MiB{drawn}",
                        client.plan().levels,
                        if coarsened > 0 {
                            format!(", coarsened {coarsened}×")
                        } else {
                            String::new()
                        },
                        cache.len(),
                        cache.total_words() * 4 / (1024 * 1024)
                    );
                }
                StepOutcome::Planned => {
                    let missing = client.missing_chunks();
                    fetched += missing.len();
                    self.status.set(format!(
                        "Browser residency: pass {passes}, fetching {} chunks…",
                        missing.len()
                    ));
                    fetch_chunks(origin, dataset, &mut client, &missing).await?;
                }
                StepOutcome::ExceedsPortableBound { required_pages } => {
                    let plan = client.plan();
                    let coarser =
                        newvolim_residency::coarser_levels(&plan.levels, &plan.level_counts)
                            .ok_or_else(|| {
                                format!(
                                    "the coarsest levels {:?} still need {required_pages} pages",
                                    plan.levels
                                )
                            })?;
                    let plan: ScenePlan = get_json(&scene_plan_url(
                        origin,
                        dataset,
                        width,
                        height,
                        0,
                        0,
                        camera.zoom,
                        Some(camera.orientation),
                        focus_xyz,
                        &excluded_channels,
                        Some(&coarser),
                    ))
                    .await?;
                    ray_words = newvolim_residency::ray_words_for_plan(&plan)?;
                    client = ClientResidency::new(plan, &ray_words, client.into_cache())?;
                    coarsened += 1;
                }
            }
        };
        self.chunk_cache.set_value(Some(client.into_cache()));
        Ok(summary)
    }

    /// Finish a browser frame: draw 3D detection markers over the intensity result, ordered
    /// against each other in their own depth buffer, then composite vector annotations and
    /// present. Returns a status suffix naming the marker counts.
    #[allow(clippy::too_many_arguments)]
    async fn composite_browser_overlays(
        self,
        origin: &str,
        dataset: &str,
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        camera: Camera,
        focus_xyz: Option<[f32; 3]>,
        plan: &newvolim_residency::ScenePlan,
        mut rgba: Vec<u8>,
        depths: Vec<f32>,
    ) -> Result<String, String> {
        let overlays = self.object_overlay_requests();
        let selected_labels = self.selected_label_overlay_requests();
        let mut status = String::new();
        if overlays.is_empty() && selected_labels.is_empty() {
            self.object_marker_stats.set(None);
        } else {
            let url = object_markers_url(
                origin,
                dataset,
                &overlays,
                &selected_labels,
                newvolim_protocol::DEFAULT_3D_OBJECT_BUDGET,
                self.feature_generation.get_untracked(),
            );
            let cached = self.object_marker_cache.with_value(|cache| {
                cache
                    .as_ref()
                    .filter(|(key, _)| *key == url)
                    .map(|(_, set)| set.clone())
            });
            let markers = match cached {
                Some(markers) => markers,
                None => {
                    let bytes = get_bytes(&url).await?;
                    let markers =
                        std::sync::Arc::new(newvolim_residency::points::MarkerSet::decode(&bytes)?);
                    self.object_marker_cache
                        .set_value(Some((url, markers.clone())));
                    markers
                }
            };
            let projection = newvolim_residency::points::ProjectionCamera::from(&plan.camera);
            let started = js_sys::Date::now();
            newvolim_residency::points::overlay_marker_set_with_volume_depth(
                &mut rgba,
                &depths,
                width,
                height,
                &projection,
                &markers,
            )?;
            let (shown, total) = (markers.shown(), markers.total());
            self.object_marker_stats.set(Some((shown, total)));
            let masks = markers.masks.len();
            let contents = match (masks, total) {
                (0, _) => format!(
                    "{shown} markers{}",
                    if shown < total {
                        format!(" of {total} (sampled)")
                    } else {
                        String::new()
                    }
                ),
                (_, 0) => format!("{masks} label volume{}", if masks == 1 { "" } else { "s" }),
                _ => format!(
                    "{masks} label volume{} · {shown} markers{}",
                    if masks == 1 { "" } else { "s" },
                    if shown < total {
                        format!(" of {total} (sampled)")
                    } else {
                        String::new()
                    }
                ),
            };
            status = format!("; {contents} in {:.0} ms", js_sys::Date::now() - started);
        }
        if self
            .annotation_layers
            .get_untracked()
            .iter()
            .any(|layer| layer.visible && !layer.annotations.is_empty())
        {
            let url = annotation_projection_url(
                origin,
                dataset,
                width,
                height,
                camera.zoom,
                camera.orientation,
                focus_xyz,
            );
            let words: Vec<u32> = get_json(&url).await?;
            let primitives = projected_annotations_from_words(&words)?;
            if !primitives.is_empty() {
                let frame =
                    palace_core::gpu::PortableFrameAttachments::new(width, height, rgba, depths)
                        .ok_or("scene colour and depth cannot form annotation attachments")?;
                rgba = palace_core::gpu::PortableAnnotationCompositeInput::new(frame, primitives)
                    .ok_or("annotation projection exceeds compositor capacity")?
                    .composite_cpu()
                    .ok_or("annotation compositor rejected the frame")?
                    .rgba;
            }
        }
        scene_webgpu_present(
            canvas,
            js_sys::Uint8ClampedArray::from(&rgba[..]),
            width,
            height,
        )
        .await
        .map_err(js_error)?;
        Ok(status)
    }

    fn handle_reply(self, reply: SocketReply) {
        match reply {
            SocketReply::Frame {
                request_id,
                render_ms,
                data_base64,
                objects_shown,
                objects_total,
                ..
            } => {
                if self.volume_inflight.get_value() == Some(request_id) {
                    self.volume_inflight.set_value(None);
                    self.volume_png
                        .set(Some(format!("data:image/png;base64,{data_base64}")));
                    self.error.set(None);
                    let markers = objects_shown.zip(objects_total);
                    self.object_marker_stats.set(markers);
                    self.status.set(format!(
                        "Server volume frame in {render_ms:.0} ms{}",
                        markers
                            .map(|(shown, total)| if shown < total {
                                format!("; {shown} of {total} detections (sampled)")
                            } else {
                                format!("; {shown} detections")
                            })
                            .unwrap_or_default()
                    ));
                    self.update_busy();
                    if self.volume_dirty.get_value() {
                        self.request_volume();
                    }
                }
            }
            SocketReply::Orthogonal {
                request_id,
                render_ms,
                xy_base64,
                xz_base64,
                yz_base64,
                voxel_shape_xyz,
                crosshair_xyz,
                pyramid_levels,
                viewport,
                pyramid_shapes_xyz,
                voxel_spacing_xyz,
                spatial_units_xyz,
                timepoint,
                timepoint_count,
                ..
            } => {
                if let Some(pending) = self
                    .ortho_pending
                    .get_value()
                    .filter(|pending| pending.request_id == request_id)
                {
                    self.ortho_pending.set_value(None);
                    let first_artifact = !self.dataset_layout_ready.get_untracked();
                    self.voxel_shape.set(Some(voxel_shape_xyz));
                    self.pyramid_shapes_xyz.set(pyramid_shapes_xyz);
                    self.voxel_spacing.set(voxel_spacing_xyz);
                    self.spatial_units.set(spatial_units_xyz);
                    self.timepoint.set(timepoint);
                    self.timepoint_count.set(timepoint_count.max(1));
                    let mut capture = pending.capture;
                    // Until navigation is initialized, the request sends no crosshair and the
                    // server chooses one. The returned image is registered to that authoritative
                    // cut, not to the placeholder crosshair captured before the request. The same
                    // assignment records any server-side clamping later.
                    capture.crosshair_xyz = crosshair_xyz;
                    capture.timepoint = timepoint;
                    if first_artifact {
                        self.crosshair.set(crosshair_xyz);
                        if !capture.navigation_seeded {
                            capture.focus_xyz = crosshair_xyz.map(|value| value as f64 + 0.5);
                            capture.zooms = [1.0; 3];
                            self.focus.set(capture.focus_xyz);
                            self.zoom_2d.set(PerPlane::from_fn(|_| 1.0));
                        }
                        self.navigation_seeded.set_value(true);
                        let z_radius = 16_u32;
                        self.sam_z_start
                            .set(crosshair_xyz[2].saturating_sub(z_radius));
                        self.sam_z_end.set(
                            crosshair_xyz[2]
                                .saturating_add(z_radius)
                                .min(voxel_shape_xyz[2].saturating_sub(1)),
                        );
                        if voxel_shape_xyz[2] == 1 {
                            self.pane_preset.set(PanePreset::TwoDReview);
                            self.set_view_mode(ViewMode::Xy);
                        } else {
                            self.pane_preset.set(PanePreset::VolumeReview);
                            self.request_volume();
                        }
                        // Keep the provisional grid hidden until its final pane visibility and
                        // control set have reached layout. This also remeasures tile geometry.
                        request_animation_frame(move || {
                            self.layout_tick.update(|tick| *tick += 1);
                            self.dataset_layout_ready.set(true);
                        });
                    }
                    self.slices.set(Some(Slices {
                        images: PerPlane {
                            xy: format!("data:image/png;base64,{xy_base64}"),
                            xz: format!("data:image/png;base64,{xz_base64}"),
                            yz: format!("data:image/png;base64,{yz_base64}"),
                        },
                        viewport,
                        capture,
                    }));
                    self.error.set(None);
                    self.status.set(match pyramid_levels {
                        Some([xy, xz, yz]) => {
                            format!("Slices XY L{xy}, XZ L{xz}, YZ L{yz} in {render_ms:.0} ms")
                        }
                        None => format!("Slices in {render_ms:.0} ms"),
                    });
                    self.update_busy();
                    if self.ortho_dirty.get_value() {
                        self.request_orthogonal();
                    }
                }
            }
            SocketReply::Channels { layers, .. } => self.layers.set(layers),
            SocketReply::Error {
                request_id,
                status,
                message,
                code,
            } => {
                let volume = request_id.is_some() && self.volume_inflight.get_value() == request_id;
                if volume {
                    self.volume_inflight.set_value(None);
                }
                if request_id.is_some()
                    && self
                        .ortho_pending
                        .get_value()
                        .map(|pending| pending.request_id)
                        == request_id
                {
                    self.ortho_pending.set_value(None);
                }
                self.update_busy();
                if code.as_deref() == Some("unrenderable") {
                    // The dataset's storage rules this view out; the message says what to
                    // change. A 3D refusal lives in the volume pane, where 2D frames do not
                    // clear it.
                    if volume {
                        self.volume_png.set(None);
                        self.volume_unrenderable.set(Some(message.clone()));
                    }
                    self.fail(message);
                } else {
                    self.fail(format!("server {status}: {message}"));
                }
            }
        }
    }

    /// Move the crosshair to a voxel (from the sliders or the orientation box): the focus goes
    /// to that voxel's centre.
    pub fn move_crosshair(self, next: [u32; 3]) {
        let Some(shape) = self.voxel_shape.get_untracked() else {
            return;
        };
        let clamped = [
            next[0].min(shape[0].saturating_sub(1)),
            next[1].min(shape[1].saturating_sub(1)),
            next[2].min(shape[2].saturating_sub(1)),
        ];
        let next_focus = clamped.map(|v| v as f64 + 0.5);
        let moved = self.focus.get_untracked() != next_focus;
        self.focus.set(next_focus);
        if clamped != self.crosshair.get_untracked() {
            self.crosshair.set(clamped);
            self.show_cached_sam_propagation_slice(clamped[2]);
            if !self.uses_plane_tile_cache() {
                self.request_orthogonal();
            }
        }
        if moved && self.view_mode.get_untracked().shows_volume() {
            self.request_interactive_volume();
        }
    }

    fn show_cached_sam_propagation_slice(self, z: u32) {
        let Some(status) = self.sam_propagation.get_untracked() else {
            return;
        };
        let Some((_, _, mask)) = self
            .sam_propagation_masks
            .get_untracked()
            .into_iter()
            .find(|(revision, loaded, _)| *revision == status.revision && *loaded == z)
        else {
            return;
        };
        self.sam_preview.set(Some(SamPreviewResponse {
            prompt_revision: status.prompt_revision,
            image_recipe_revision: self.tile_generation.get_untracked(),
            candidates: vec![SamMaskCandidate {
                candidate: 0,
                score: 1.0,
                mask: Some(mask),
                boundary: Vec::new(),
            }],
            selected_candidate: 0,
            predictor: "blockflow-sam2.1-video".into(),
        }));
        self.sam_candidate.set(0);
        self.sam_propagation_preview_z.set(Some(z));
    }

    /// Move the focus continuously (a pan): the crosshair follows as its floor, and the slices
    /// are re-cut only when that integer changes.
    pub fn set_focus(self, next: [f64; 3]) {
        let Some(shape) = self.voxel_shape.get_untracked() else {
            return;
        };
        let clamped: [f64; 3] =
            std::array::from_fn(|axis| next[axis].clamp(0.0, shape[axis].max(1) as f64));
        let moved = self.focus.get_untracked() != clamped;
        self.focus.set(clamped);
        let crosshair: [u32; 3] = std::array::from_fn(|axis| {
            (clamped[axis].floor() as u32).min(shape[axis].saturating_sub(1))
        });
        if crosshair != self.crosshair.get_untracked() {
            self.crosshair.set(crosshair);
            self.show_cached_sam_propagation_slice(crosshair[2]);
            if !self.uses_plane_tile_cache() {
                self.request_orthogonal();
            }
        }
        if moved && self.view_mode.get_untracked().shows_volume() {
            self.request_interactive_volume();
        }
    }

    pub fn orbit_by(self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        self.camera
            .update(|camera| camera.orientation = drag_orientation(camera.orientation, dx, dy));
        self.request_interactive_volume();
    }

    pub fn zoom_by(self, factor: f32) {
        self.camera.update(|camera| {
            camera.zoom = (camera.zoom * factor).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1)
        });
        self.request_interactive_volume();
    }

    fn request_interactive_volume(self) {
        self.volume_preview.set_value(true);
        let generation = self.volume_preview_generation.get_value().wrapping_add(1);
        self.volume_preview_generation.set_value(generation);
        self.request_volume();
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(INTERACTION_SETTLE_MS).await;
            if self.volume_preview_generation.get_value() == generation {
                self.volume_preview.set_value(false);
                self.request_volume();
            }
        });
    }

    pub fn set_renderer(self, renderer: Renderer) {
        self.notice.set(None);
        if self.renderer.get_untracked() != renderer {
            self.renderer.set(renderer);
            self.request_volume();
        }
    }

    pub fn set_view_mode(self, mode: ViewMode) {
        self.notice.set(None);
        self.view_mode.set(mode);
        if self.gate_editor.get_untracked().is_none()
            && self.pane_preset.get_untracked() != PanePreset::TwoDProfile
        {
            if mode == ViewMode::Grid {
                self.pane_preset.set(PanePreset::VolumeReview);
            } else if mode == ViewMode::Xy
                && self
                    .voxel_shape
                    .get_untracked()
                    .is_some_and(|shape| shape[2] == 1)
            {
                self.pane_preset.set(PanePreset::TwoDReview);
            }
        }
        // The mode's classes and hidden panes must reach browser layout before anything reads
        // clientWidth/clientHeight for the replacement geometry.
        request_animation_frame(move || {
            self.layout_tick.update(|tick| *tick += 1);
            self.request_orthogonal();
            self.request_volume();
        });
    }

    fn relayout(self) {
        request_animation_frame(move || {
            self.layout_tick.update(|tick| *tick += 1);
            self.request_orthogonal();
            self.request_volume();
        });
    }

    fn pane_layout(self) -> PaneLayout {
        let preset = self.pane_preset.get();
        if matches!(
            preset,
            PanePreset::TwoDGate
                | PanePreset::TwoDProfile
                | PanePreset::TwoDLineage
                | PanePreset::TwoDSeries
                | PanePreset::VolumeMovie
                | PanePreset::TwoDMovie
        ) || self.view_mode.get() == ViewMode::Grid
        {
            return preset.layout(self.analysis_split_ratio.get(), self.grid_split_ratio.get());
        }
        let content = match self.view_mode.get() {
            ViewMode::Grid => unreachable!(),
            ViewMode::Xy => PaneContent::Slice(Plane::Xy),
            ViewMode::Xz => PaneContent::Slice(Plane::Xz),
            ViewMode::Yz => PaneContent::Slice(Plane::Yz),
            ViewMode::Volume => PaneContent::Volume3D,
        };
        PaneLayout::Leaf {
            id: PaneId(0),
            content,
        }
    }

    fn set_pane_preset(self, preset: PanePreset) {
        self.pane_preset.set(preset);
        match preset {
            PanePreset::VolumeReview | PanePreset::VolumeGate => self.view_mode.set(ViewMode::Grid),
            PanePreset::VolumeMovie => self.view_mode.set(ViewMode::Volume),
            PanePreset::TwoDReview
            | PanePreset::TwoDGate
            | PanePreset::TwoDProfile
            | PanePreset::TwoDLineage
            | PanePreset::TwoDSeries => self.view_mode.set(ViewMode::Xy),
            PanePreset::TwoDMovie => self.view_mode.set(ViewMode::Xy),
        }
        self.relayout();
    }

    /// One channel edit: shown at once, sent latest-only, then both frames follow.
    pub fn set_channel(self, layer_id: u64, channel: usize, state: ChannelStateInput) {
        self.layers.update(|layers| {
            if let Some(slot) = layers
                .iter_mut()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| layer.channels.get_mut(channel))
            {
                if slot.enabled != state.enabled
                    || slot.color_srgb != state.color_srgb
                    || slot.opacity != state.opacity
                    || slot.inverted != state.inverted
                {
                    self.channel_tile_dirty.set_value(true);
                }
                slot.enabled = state.enabled;
                slot.color_srgb = state.color_srgb;
                slot.window_start = state.window_start;
                slot.window_end = state.window_end;
                slot.opacity = state.opacity;
                slot.inverted = state.inverted;
            }
        });
        let edit = ChannelEdit {
            layer_id,
            channel,
            state,
        };
        if self.channel_inflight.get_value() {
            self.channel_dirty.set_value(Some(edit));
            return;
        }
        self.post_channel(edit);
    }

    /// Show or hide one image layer. With every image layer hidden, 3D shows the detection
    /// markers and annotations on an empty frame and 2D shows overlays on the background.
    pub fn set_layer_visible(self, layer_id: u64, visible: bool) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        self.layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.layer_id == layer_id) {
                layer.visible = visible;
            }
        });
        let url = layer_visibility_url(&self.origin.get_untracked(), &dataset, layer_id);
        spawn_local(async move {
            match put_json::<Vec<LayerChannelSummary>, _>(&url, &LayerVisibility { visible }).await
            {
                Ok(layers) => {
                    self.layers.set(layers);
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
            self.volume_unrenderable.set(None);
            self.tile_generation
                .update(|generation| *generation = generation.wrapping_add(1));
            self.queue_sam_work_area_save();
            self.request_orthogonal();
            self.request_volume();
        });
    }

    /// Whether any image layer is shown with at least one enabled channel; with none, panes
    /// draw overlays alone (a layer whose channels are all switched off counts as hidden).
    pub fn any_image_visible(self) -> bool {
        self.layers.with(|layers| {
            layers
                .iter()
                .any(|layer| layer.visible && layer.channels.iter().any(|channel| channel.enabled))
        })
    }

    pub fn set_slice_window(self, layer_id: u64, channel: usize, window: [f64; 2]) {
        if !window.iter().all(|value| value.is_finite()) || window[0] >= window[1] {
            return;
        }
        self.slice_windows.update(|windows| {
            windows.insert((layer_id, channel), window);
        });
        self.tile_generation
            .update(|generation| *generation = generation.wrapping_add(1));
        self.queue_sam_work_area_save();
        // The same transfer function drives slices and volumes. Persist it through the normal
        // channel edit path so the server renderer and browser scene planner see the same LUT.
        let state = self.layers.with_untracked(|layers| {
            layers
                .iter()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| {
                    layer
                        .channels
                        .iter()
                        .find(|candidate| candidate.source_index == channel)
                })
                .map(|current| {
                    let mut state = current.to_input();
                    [state.window_start, state.window_end] = window;
                    state
                })
        });
        if let Some(state) = state {
            self.set_channel(layer_id, channel, state);
        }
    }

    pub fn set_volume_channel_enabled(self, layer_id: u64, channel: usize, enabled: bool) {
        self.volume_channel_exclusions.update(|excluded| {
            if enabled {
                excluded.remove(&(layer_id, channel));
            } else {
                excluded.insert((layer_id, channel));
            }
        });
        self.request_volume();
    }

    fn post_channel(self, edit: ChannelEdit) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = channels_url(&self.origin.get_untracked(), &dataset);
        self.channel_inflight.set_value(true);
        self.update_busy();
        spawn_local(async move {
            match post_json::<Vec<LayerChannelSummary>, _>(&url, &edit).await {
                Ok(layers) => {
                    // Keep the page's own newer edits over the server's echo.
                    if self.channel_dirty.get_value().is_none() {
                        self.layers.set(layers);
                    }
                    self.error.set(None);
                }
                Err(message) => self.fail(message),
            }
            self.channel_inflight.set_value(false);
            self.update_busy();
            if let Some(next) = self.channel_dirty.get_value() {
                self.channel_dirty.set_value(None);
                self.post_channel(next);
            } else {
                if self.channel_tile_dirty.get_value() {
                    self.channel_tile_dirty.set_value(false);
                    self.tile_generation
                        .update(|generation| *generation = generation.wrapping_add(1));
                    self.queue_sam_work_area_save();
                }
                self.request_orthogonal();
                self.request_volume();
            }
        });
    }

    pub fn add_layer(self, layer_dataset: String) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let url = layers_url(&self.origin.get_untracked(), &dataset);
        self.status.set(format!("Adding layer {layer_dataset}…"));
        spawn_local(async move {
            match post_json::<Vec<LayerChannelSummary>, _>(
                &url,
                &LayerRequest {
                    dataset: layer_dataset,
                },
            )
            .await
            {
                Ok(layers) => {
                    self.layers.set(layers);
                    self.error.set(None);
                    self.status.set("Layer added".into());
                    self.request_orthogonal();
                    self.request_volume();
                }
                Err(message) => self.fail(message),
            }
        });
    }
}

// ---- the browser renderer's plumbing -------------------------------------------------------

/// Hand the desktop's WGSL to the script once; it is the same constant the server dispatches.
fn install_shader() -> Result<(), String> {
    let module = js_sys::Reflect::get(&window(), &JsValue::from_str("newvolimSceneWebGpu"))
        .map_err(js_error)?;
    if module.is_undefined() {
        return Err("scene-webgpu.js did not load".into());
    }
    let installed =
        js_sys::Reflect::get(&module, &JsValue::from_str("shader")).map_err(js_error)?;
    if installed.is_null() || installed.is_undefined() {
        js_sys::Reflect::set(
            &module,
            &JsValue::from_str("shader"),
            &JsValue::from_str(palace_core::gpu::SCENE_DVR_SHADER),
        )
        .map_err(js_error)?;
    }
    Ok(())
}

async fn dispatch_on_gpu(
    dispatch: &palace_core::gpu::SceneDvrDispatch,
) -> Result<(Vec<u32>, Vec<u32>), String> {
    let pages = js_sys::Array::new();
    for page in &dispatch.pages {
        pages.push(&js_sys::Uint32Array::from(&page[..]));
    }
    let result = scene_webgpu_dispatch(
        pages,
        js_sys::Uint32Array::from(&dispatch.scene_data[..]),
        js_sys::Uint32Array::from(&dispatch.rays[..]),
        js_sys::Uint32Array::from(&dispatch.params[..]),
        dispatch.request_capacity as u32,
        dispatch.output_words as u32,
        dispatch.workgroups,
    )
    .await
    .map_err(js_error)?;
    let field = |name: &str| -> Result<Vec<u32>, String> {
        js_sys::Reflect::get(&result, &JsValue::from_str(name))
            .map_err(js_error)?
            .dyn_into::<js_sys::Uint32Array>()
            .map(|array| array.to_vec())
            .map_err(|_| format!("dispatch result has no {name} words"))
    };
    let output = field("output")?;
    let requests = field("requests")?;
    if output.len() != dispatch.output_words || requests.len() != dispatch.request_capacity {
        return Err("dispatch returned buffers of the wrong size".into());
    }
    Ok((output, requests))
}

/// Fetch the missing chunks grouped by (layer, level, channel), in batches, and insert them.
async fn fetch_chunks(
    origin: &str,
    dataset: &str,
    client: &mut newvolim_residency::ClientResidency,
    missing: &[newvolim_residency::ChunkRequest],
) -> Result<(), String> {
    let mut groups: Vec<((u64, u32, u32), Vec<newvolim_residency::ChunkRequest>)> = Vec::new();
    for request in missing {
        let key = (request.layer_id, request.level, request.source_index);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(*request),
            None => groups.push((key, vec![*request])),
        }
    }
    let url = scene_chunks_url(origin, dataset);
    for ((layer_id, level, source_index), requests) in groups {
        for batch in requests.chunks(CHUNKS_PER_REQUEST) {
            let body = SceneChunksRequest {
                layer_id,
                level,
                source_index,
                chunks: batch.iter().map(|r| r.chunk_xyz).collect(),
            };
            let bytes = post_bytes(&url, &body).await?;
            let chunks = chunks_from_le_bytes(&bytes, batch.len())?;
            for (request, words) in batch.iter().zip(chunks) {
                client.insert_chunk(request, words);
            }
        }
    }
    Ok(())
}

/// The server's storage refusals (`newvolim_portable::render_budget`) start with these; an HTTP
/// error carries one somewhere in its text.
fn is_unrenderable_message(message: &str) -> bool {
    message.contains("Cannot render 3D:") || message.contains("Cannot render 2D:")
}

/// The refusal itself, without whatever transport prefix an HTTP error put before it.
fn unrenderable_text(message: &str) -> String {
    ["Cannot render 3D:", "Cannot render 2D:"]
        .iter()
        .find_map(|prefix| message.find(prefix))
        .map(|start| message[start..].to_owned())
        .unwrap_or_else(|| message.to_owned())
}

fn js_error(error: JsValue) -> String {
    error
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(&error, &JsValue::from_str("message"))
                .ok()
                .and_then(|m| m.as_string())
        })
        .unwrap_or_else(|| format!("{error:?}"))
}

fn projected_annotations_from_words(
    words: &[u32],
) -> Result<Vec<palace_core::gpu::ProjectedAnnotationPrimitive>, String> {
    if !words.len().is_multiple_of(13) {
        return Err("annotation projection has an incomplete record".into());
    }
    words
        .chunks_exact(13)
        .map(|record| {
            let color = record[2].to_be_bytes();
            let color = [color[1], color[2], color[3]];
            let vertices: [[f32; 3]; 3] = std::array::from_fn(|index| {
                std::array::from_fn(|axis| f32::from_bits(record[4 + index * 3 + axis]))
            });
            let id = u64::from(record[1]);
            let primitive = match record[0] {
                1 => palace_core::gpu::ProjectedAnnotationPrimitive::point(
                    id,
                    color,
                    f32::from_bits(record[3]),
                    vertices[0],
                ),
                2 => palace_core::gpu::ProjectedAnnotationPrimitive::segment(
                    id,
                    color,
                    f32::from_bits(record[3]),
                    vertices[0],
                    vertices[1],
                ),
                3 => palace_core::gpu::ProjectedAnnotationPrimitive::triangle(id, color, vertices),
                _ => return Err("annotation projection has an unknown primitive kind".into()),
            };
            primitive.ok_or_else(|| "annotation projection contains invalid coordinates".into())
        })
        .collect()
}

// ---- HTTP -------------------------------------------------------------------------------

fn csrf_token() -> Option<String> {
    window()
        .document()?
        .dyn_into::<web_sys::HtmlDocument>()
        .ok()?
        .cookie()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|item| item.strip_prefix("rozt_csrf=").map(str::to_owned))
}

fn mutation_request(request: gloo_net::http::RequestBuilder) -> gloo_net::http::RequestBuilder {
    match csrf_token() {
        Some(token) => request.header("x-rozt-csrf", &token),
        None => request,
    }
}

fn download_bytes(bytes: &[u8], filename: &str) -> Result<(), String> {
    let array = js_sys::Uint8Array::from(bytes);
    let parts = js_sys::Array::new();
    parts.push(&array);
    let blob = web_sys::Blob::new_with_u8_array_sequence(&parts).map_err(js_error)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(js_error)?;
    let document = window().document().ok_or("browser has no document")?;
    let anchor = document
        .create_element("a")
        .map_err(js_error)?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "could not create a download link".to_owned())?;
    anchor.set_href(&url);
    anchor.set_download(filename);
    anchor.click();
    web_sys::Url::revoke_object_url(&url).map_err(js_error)
}

async fn post_bytes<B: serde::Serialize>(url: &str, body: &B) -> Result<Vec<u8>, String> {
    let request = mutation_request(gloo_net::http::Request::post(url))
        .json(body)
        .map_err(|error| format!("POST {url}: {error}"))?;
    let response = request
        .send()
        .await
        .map_err(|error| format!("POST {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "POST {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .binary()
        .await
        .map_err(|error| format!("POST {url}: {error}"))
}

async fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    let response = gloo_net::http::Request::get(url)
        .send()
        .await
        .map_err(|error| format!("GET {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "GET {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("GET {url}: {error}"))
}

async fn get_bytes(url: &str) -> Result<Vec<u8>, String> {
    let response = gloo_net::http::Request::get(url)
        .send()
        .await
        .map_err(|error| format!("GET {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "GET {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .binary()
        .await
        .map_err(|error| format!("GET {url}: {error}"))
}

async fn post_json<T: serde::de::DeserializeOwned, B: serde::Serialize>(
    url: &str,
    body: &B,
) -> Result<T, String> {
    let request = mutation_request(gloo_net::http::Request::post(url))
        .json(body)
        .map_err(|error| format!("POST {url}: {error}"))?;
    let response = request
        .send()
        .await
        .map_err(|error| format!("POST {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "POST {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("POST {url}: {error}"))
}

async fn post_json_abortable<T: serde::de::DeserializeOwned, B: serde::Serialize>(
    url: &str,
    body: &B,
    signal: &web_sys::AbortSignal,
) -> Result<T, String> {
    let request = mutation_request(gloo_net::http::Request::post(url))
        .abort_signal(Some(signal))
        .json(body)
        .map_err(|error| format!("POST {url}: {error}"))?;
    let response = request
        .send()
        .await
        .map_err(|error| format!("POST {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "POST {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("POST {url}: {error}"))
}

async fn put_json<T: serde::de::DeserializeOwned, B: serde::Serialize>(
    url: &str,
    body: &B,
) -> Result<T, String> {
    let request = mutation_request(gloo_net::http::Request::put(url))
        .json(body)
        .map_err(|error| format!("PUT {url}: {error}"))?;
    let response = request
        .send()
        .await
        .map_err(|error| format!("PUT {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "PUT {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("PUT {url}: {error}"))
}

async fn patch_json<T: serde::de::DeserializeOwned, B: serde::Serialize>(
    url: &str,
    body: &B,
) -> Result<T, String> {
    let request = mutation_request(gloo_net::http::Request::patch(url))
        .json(body)
        .map_err(|error| format!("PATCH {url}: {error}"))?;
    let response = request
        .send()
        .await
        .map_err(|error| format!("PATCH {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "PATCH {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("PATCH {url}: {error}"))
}

async fn delete_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    let response = mutation_request(gloo_net::http::Request::delete(url))
        .send()
        .await
        .map_err(|error| format!("DELETE {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "DELETE {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("DELETE {url}: {error}"))
}

async fn patch_binary<T: serde::de::DeserializeOwned>(
    url: &str,
    content_type: &str,
    body: Vec<u8>,
) -> Result<T, String> {
    let response = mutation_request(gloo_net::http::Request::patch(url))
        .header("Content-Type", content_type)
        .body(body)
        .map_err(|error| format!("PATCH {url}: {error}"))?
        .send()
        .await
        .map_err(|error| format!("PATCH {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "PATCH {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<T>()
        .await
        .map_err(|error| format!("PATCH {url}: {error}"))
}

async fn put_geojson(url: &str, text: String) -> Result<AnnotationLayer, String> {
    let response = mutation_request(gloo_net::http::Request::put(url))
        .header("Content-Type", "application/geo+json")
        .body(text)
        .map_err(|error| format!("PUT {url}: {error}"))?
        .send()
        .await
        .map_err(|error| format!("PUT {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "PUT {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    response
        .json::<AnnotationLayer>()
        .await
        .map_err(|error| format!("PUT {url}: {error}"))
}

async fn delete_request(url: &str) -> Result<(), String> {
    let response = mutation_request(gloo_net::http::Request::delete(url))
        .send()
        .await
        .map_err(|error| format!("DELETE {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "DELETE {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    Ok(())
}

async fn post_empty(url: &str) -> Result<(), String> {
    let response = mutation_request(gloo_net::http::Request::post(url))
        .send()
        .await
        .map_err(|error| format!("POST {url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "POST {url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    Ok(())
}

/// One query-string parameter of the page's own URL, percent-decoded for the plain cases.
fn query_parameter(name: &str) -> Option<String> {
    let search = window().location().search().ok()?;
    let query = search.strip_prefix('?').unwrap_or(&search);
    serde_urlencoded::from_str::<HashMap<String, String>>(query)
        .ok()?
        .remove(name)
}

fn save_pane_preset(preset: PanePreset, mode: ViewMode) -> SavedPanePreset {
    match (preset, mode) {
        (PanePreset::VolumeReview, ViewMode::Volume) => SavedPanePreset::Volume,
        (PanePreset::TwoDReview, ViewMode::Xz) => SavedPanePreset::Xz,
        (PanePreset::TwoDReview, ViewMode::Yz) => SavedPanePreset::Yz,
        (PanePreset::VolumeReview, _) => SavedPanePreset::VolumeReview,
        (PanePreset::VolumeGate, _) => SavedPanePreset::VolumeGate,
        (PanePreset::VolumeMovie, _) => SavedPanePreset::VolumeMovie,
        (PanePreset::TwoDReview, _) => SavedPanePreset::TwoDReview,
        (PanePreset::TwoDGate, _) => SavedPanePreset::TwoDGate,
        (PanePreset::TwoDProfile, _) => SavedPanePreset::TwoDProfile,
        (PanePreset::TwoDLineage, _) => SavedPanePreset::TwoDLineage,
        (PanePreset::TwoDSeries, _) => SavedPanePreset::TwoDSeries,
        (PanePreset::TwoDMovie, _) => SavedPanePreset::TwoDMovie,
    }
}

fn apply_saved_pane(session: Session, saved: SavedPanePreset) {
    match saved {
        SavedPanePreset::Xz => session.set_view_mode(ViewMode::Xz),
        SavedPanePreset::Yz => session.set_view_mode(ViewMode::Yz),
        SavedPanePreset::Volume => session.set_view_mode(ViewMode::Volume),
        SavedPanePreset::VolumeReview => session.set_pane_preset(PanePreset::VolumeReview),
        SavedPanePreset::VolumeGate => session.set_pane_preset(PanePreset::VolumeGate),
        SavedPanePreset::VolumeMovie => session.set_pane_preset(PanePreset::VolumeMovie),
        SavedPanePreset::TwoDReview => session.set_pane_preset(PanePreset::TwoDReview),
        SavedPanePreset::TwoDGate => session.set_pane_preset(PanePreset::TwoDGate),
        SavedPanePreset::TwoDProfile => session.set_pane_preset(PanePreset::TwoDProfile),
        SavedPanePreset::TwoDLineage => session.set_pane_preset(PanePreset::TwoDLineage),
        SavedPanePreset::TwoDSeries => session.set_pane_preset(PanePreset::TwoDSeries),
        SavedPanePreset::TwoDMovie => session.set_pane_preset(PanePreset::TwoDMovie),
    }
}

fn save_gate(gate: &GateDefinition) -> SavedGateDefinition {
    SavedGateDefinition {
        all: gate
            .all
            .iter()
            .map(|clause| match clause {
                GateClause::Range { range } => SavedGateClause::Range {
                    column: range.column.clone(),
                    min: range.min,
                    max: range.max,
                },
                GateClause::Polygon { polygon } => SavedGateClause::Polygon {
                    x: polygon.x.clone(),
                    y: polygon.y.clone(),
                    vertices: polygon.vertices.clone(),
                },
                GateClause::Frame { frame } => SavedGateClause::Frame { timepoint: frame.t },
                GateClause::Track { track } => SavedGateClause::Track {
                    column: track.column.clone(),
                    statistic: track.stat.clone(),
                    min: track.min,
                    max: track.max,
                },
            })
            .collect(),
    }
}

fn load_gate(gate: SavedGateDefinition) -> GateDefinition {
    GateDefinition {
        all: gate
            .all
            .into_iter()
            .map(|clause| match clause {
                SavedGateClause::Range { column, min, max } => GateClause::Range {
                    range: RangeGate { column, min, max },
                },
                SavedGateClause::Polygon { x, y, vertices } => GateClause::Polygon {
                    polygon: PolygonGate { x, y, vertices },
                },
                SavedGateClause::Frame { timepoint } => GateClause::Frame {
                    frame: FrameGate { t: timepoint },
                },
                SavedGateClause::Track {
                    column,
                    statistic,
                    min,
                    max,
                } => GateClause::Track {
                    track: TrackGate {
                        column,
                        stat: statistic,
                        min,
                        max,
                    },
                },
            })
            .collect(),
    }
}

fn show_share_link(relative: &str) {
    let origin = window().location().origin().unwrap_or_default();
    let url = format!("{}{}", origin.trim_end_matches('/'), relative);
    let _ = window().prompt_with_message_and_default("Copy this shared view link", &url);
}

fn update_workspace_url(page: WorkspacePage, dataset: Option<&str>, job: Option<&str>) {
    let location = window().location();
    let Ok(pathname) = location.pathname() else {
        return;
    };
    let mut query = Vec::new();
    match page {
        WorkspacePage::Datasets => {}
        WorkspacePage::Plates => {
            query.push("page=plates".to_owned());
            if let Some(plate) = dataset {
                let encoded = js_sys::encode_uri_component(plate)
                    .as_string()
                    .unwrap_or_default();
                query.push(format!("plate={encoded}"));
            }
        }
        WorkspacePage::Analysis => {
            query.push("page=analysis".to_owned());
            if let Some(collection) = dataset {
                let encoded = js_sys::encode_uri_component(collection)
                    .as_string()
                    .unwrap_or_default();
                query.push(format!("collection={encoded}"));
            }
        }
        WorkspacePage::Jobs => query.push("page=jobs".to_owned()),
        WorkspacePage::Dataset => {
            if let Some(dataset) = dataset {
                let encoded = js_sys::encode_uri_component(dataset)
                    .as_string()
                    .unwrap_or_default();
                query.push(format!("dataset={encoded}"));
            }
        }
    }
    if let Some(job) = job {
        let encoded = js_sys::encode_uri_component(job)
            .as_string()
            .unwrap_or_default();
        query.push(format!("job={encoded}"));
    }
    let url = if query.is_empty() {
        pathname
    } else {
        format!("{pathname}?{}", query.join("&"))
    };
    if let Ok(history) = window().history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&url));
    }
}

/// A pane's size in physical pixels: the renderer's targets are sized in device pixels.
fn physical_size(element: &web_sys::Element) -> (u32, u32) {
    let scale = window().device_pixel_ratio().max(0.5);
    let size = |css: i32| ((css.max(1) as f64 * scale).floor() as u32).clamp(1, MAX_FRAME_SIDE);
    (size(element.client_width()), size(element.client_height()))
}

fn preview_size(size: (u32, u32), preview: bool) -> (u32, u32) {
    if preview {
        (size.0.div_ceil(2), size.1.div_ceil(2))
    } else {
        size
    }
}

fn fit_size_to_aspect(size: (u32, u32), aspect_width: u32, aspect_height: u32) -> (u32, u32) {
    let (width, height) = size;
    let aspect_width = u64::from(aspect_width.max(1));
    let aspect_height = u64::from(aspect_height.max(1));
    if u64::from(width) * aspect_height > u64::from(height) * aspect_width {
        (
            (u64::from(height) * aspect_width / aspect_height).max(1) as u32,
            height,
        )
    } else {
        (
            width,
            (u64::from(width) * aspect_height / aspect_width).max(1) as u32,
        )
    }
}

// ---- components ---------------------------------------------------------------------------

#[component]
pub fn App() -> impl IntoView {
    let session = Session::new();
    provide_context(session);
    session.connect();
    Effect::new(move |_| {
        let _ = session.feature_generation.get();
        if session.dataset.get_untracked().is_some()
            && session
                .object_layers
                .get_untracked()
                .iter()
                .any(|layer| layer.visible)
        {
            session.request_volume();
        }
    });
    spawn_local(async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(3_000).await;
            if session.dataset.get_untracked().is_some() {
                session.refresh_object_reviews();
                session.refresh_label_reviews();
                session.refresh_segment_maps(true);
            }
        }
    });
    window_event_listener(leptos::ev::resize, move |_| {
        session.layout_tick.update(|tick| *tick += 1);
        if session.dataset.get_untracked().is_some() {
            session.request_orthogonal();
            session.request_volume();
        }
    });
    // Leaving the Select annotation tool (Pan, a drawing tool, Esc) ends proofreading clicks.
    Effect::new(move |_| {
        if session.annotation_tool.get() != AnnotationTool::Select
            && session.proofread.with_untracked(|s| s.tool.is_some())
        {
            session.set_proof_tool(None);
        }
    });
    window_event_listener(leptos::ev::keydown, move |ev| {
        let tag = ev
            .target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .map(|element| element.tag_name())
            .unwrap_or_default();
        if matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
            return;
        }
        if session.workspace_page.get_untracked() != WorkspacePage::Plates
            && session.proof_shortcut(&ev)
        {
            ev.prevent_default();
            return;
        }
        if session.workspace_page.get_untracked() == WorkspacePage::Plates
            && session.selected_plate.get_untracked().is_some()
            && matches!(
                ev.key().as_str(),
                "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown"
            )
        {
            ev.prevent_default();
            match ev.key().as_str() {
                "ArrowLeft" => session.move_plate_well(0, -1),
                "ArrowRight" => session.move_plate_well(0, 1),
                "ArrowUp" => session.move_plate_well(-1, 0),
                "ArrowDown" => session.move_plate_well(1, 0),
                _ => unreachable!(),
            }
        } else if ev.key() == " " {
            ev.prevent_default();
            session.temporary_pan.set(true);
        } else if (ev.ctrl_key() || ev.meta_key()) && ev.key().eq_ignore_ascii_case("z") {
            ev.prevent_default();
            if is_sam_tool(session.annotation_tool.get_untracked()) {
                if ev.shift_key() {
                    session.redo_sam_prompt();
                } else {
                    session.undo_sam_prompt();
                }
            } else {
                session.undo_annotations();
            }
        } else if (ev.ctrl_key() || ev.meta_key()) && ev.key().eq_ignore_ascii_case("y") {
            ev.prevent_default();
            if is_sam_tool(session.annotation_tool.get_untracked()) {
                session.redo_sam_prompt();
            }
        } else if matches!(ev.key().as_str(), "[" | "]" | "{" | "}")
            && is_sam_brush_tool(session.annotation_tool.get_untracked())
        {
            ev.prevent_default();
            let factor = if matches!(ev.key().as_str(), "[" | "{") {
                0.8
            } else {
                1.25
            };
            session
                .sam_brush_diameter
                .update(|diameter| *diameter = (*diameter * factor).clamp(2.0, 512.0));
        } else if matches!(ev.key().as_str(), "[" | "]" | "{" | "}")
            && session.selected_track.get_untracked().is_some()
        {
            ev.prevent_default();
            match ev.key().as_str() {
                "[" => session.step_track(-1),
                "]" => session.step_track(1),
                "{" => session.jump_lineage(false),
                _ => session.jump_lineage(true),
            }
        } else if ev.key() == "Escape" {
            session.annotation_draft.set(Vec::new());
            session.gate_polygon_draft.set(Vec::new());
            session.annotation_tool.set(AnnotationTool::Pan);
        } else if ev.key() == "Enter" && session.gate_polygon_draft.get_untracked().len() >= 3 {
            session.set_polygon_gate(session.gate_polygon_draft.get_untracked(), ev.shift_key());
            session.gate_polygon_draft.set(Vec::new());
        } else if ev.key() == "Enter"
            && session.annotation_tool.get_untracked() == AnnotationTool::SamPolygon
        {
            session.finish_sam_polygon();
        } else if ev.key() == "Enter"
            && matches!(
                session.annotation_tool.get_untracked(),
                AnnotationTool::Polygon | AnnotationTool::Polyline
            )
        {
            session.finish_annotation_draft();
        } else if ev.key() == "Delete"
            && session.annotation_tool.get_untracked() == AnnotationTool::Select
        {
            if let Some(id) = session.selected_annotation.get_untracked() {
                session.delete_annotation(id);
            }
        }
    });
    window_event_listener(leptos::ev::keyup, move |ev| {
        if ev.key() == " " {
            session.temporary_pan.set(false);
        }
    });
    window_event_listener(leptos::ev::blur, move |_| {
        session.temporary_pan.set(false);
    });
    window_event_listener(leptos::ev::beforeunload, move |ev| {
        if session
            .annotation_layers
            .get_untracked()
            .iter()
            .any(|layer| layer.dirty)
        {
            ev.prevent_default();
            ev.set_return_value("Unsaved annotations");
        }
    });
    view! {
        <Show when=move || auth_blocked(session)>
            <LoginPage/>
        </Show>
        <div class="workspace" class:auth-blocked=move || auth_blocked(session)>
            <nav class="workspace-tabs">
                <button class="brand" title="Show datasets" on:click=move |_| {
                    session.workspace_page.set(WorkspacePage::Datasets);
                    update_workspace_url(WorkspacePage::Datasets, None, None);
                }>"ROZT"</button>
                <button class="tab" class:active=move || session.workspace_page.get() == WorkspacePage::Plates on:click=move |_| session.show_plates()>
                    {move || format!("Plates ({})", session.plates.get().len())}
                </button>
                <button class="tab" class:active=move || session.workspace_page.get() == WorkspacePage::Analysis on:click=move |_| session.show_analysis()>
                    {move || format!("Analysis ({})", session.collections.get().len())}
                </button>
                <button class="tab" class:active=move || session.workspace_page.get() == WorkspacePage::Jobs on:click=move |_| session.show_jobs()>
                    {move || {
                        let jobs = session.jobs.get();
                        let active = jobs.iter().filter(|job| !job.state.terminal()).count();
                        let failed = jobs.iter().filter(|job| matches!(job.state,
                            JobLifecycleState::Failed | JobLifecycleState::Lost | JobLifecycleState::CleanupFailed)).count();
                        format!("Jobs{}{}",
                            (active > 0).then(|| format!(" ({active})")).unwrap_or_default(),
                            (failed > 0).then(|| format!(" · {failed} failed")).unwrap_or_default())
                    }}
                </button>
                <For
                    each=move || session.open_datasets.get()
                    key=|name| name.clone()
                    children=move |name| {
                        let open_name = name.clone();
                        let close_name = name.clone();
                        let active_name = name.clone();
                        view! {
                            <span class="tab" class:active=move || session.dataset.get().as_ref() == Some(&active_name) && session.workspace_page.get() == WorkspacePage::Dataset on:click=move |_| session.open(open_name.clone())>
                                {name}
                                <button class="tab-close" title="Close dataset" on:click=move |ev| { ev.stop_propagation(); session.close_tab(close_name.clone()); }>"✕"</button>
                            </span>
                        }
                    }
                />
                <span class="spacer"></span>
                <Show when=move || session.auth_session.get().is_some_and(|auth| auth.required && auth.authenticated)>
                    <Show when=move || session.readonly()>
                        <span class="readonly-badge" title="This account can view data but not change it or run jobs">"read-only"</span>
                    </Show>
                    <button class="plain-button" title="Sign out" on:click=move |_| session.logout()>{move || session.auth_session.get().and_then(|auth| auth.username).unwrap_or_default()}</button>
                </Show>
                <span class="origin">{move || session.origin.get()}</span>
            </nav>
            <Show when=move || session.workspace_page.get() == WorkspacePage::Jobs fallback=move || view! {
                <Show when=move || session.workspace_page.get() == WorkspacePage::Analysis fallback=move || view! {
                <Show when=move || session.workspace_page.get() == WorkspacePage::Plates fallback=move || view! {
                    <Show when=move || session.dataset.get().is_some() && session.workspace_page.get() == WorkspacePage::Dataset fallback=move || view! { <FrontPage/> }>
                        <div class="app-container" class:probing=move || !session.dataset_layout_ready.get()>
                        <ViewerShell/>
                        <button
                            class="panel-toggle"
                            class:collapsed=move || !session.panel_open.get()
                            title="Show or hide the layer panel"
                            on:click=move |_| session.panel_open.update(|open| *open = !*open)
                        >
                            {move || if session.panel_open.get() { "»" } else { "«" }}
                        </button>
                        <Sidebar/>
                        <Show when=move || !session.dataset_layout_ready.get()>
                            <div class="dataset-loading">
                                // A refused first view is an answer, not a wait: no busy dot,
                                // and the action that fixes the store.
                                <Show when=move || !dataset_refused(session) fallback=|| view! {
                                    <span class="refused-title">"This dataset cannot be displayed as stored."</span>
                                }>
                                    <span class="busy">"●"</span>
                                    <span>{move || session.status.get()}</span>
                                </Show>
                                <Show when=move || session.error.get().is_some()>
                                    <span class="error">{move || session.error.get().unwrap_or_default()}</span>
                                </Show>
                                // A dataset whose 2D view is refused never finishes loading; say
                                // what its storage allows in 3D as well.
                                {move || {
                                    let shown = session.error.get().unwrap_or_default();
                                    session.layers.get().into_iter()
                                        .filter_map(|layer| layer.storage?.three_d_error)
                                        .filter(|error| *error != shown)
                                        .map(|error| view! { <span class="error">{error}</span> })
                                        .collect_view()
                                }}
                                <Show when=move || dataset_refused(session)>
                                    {move || session.dataset.get().map(|dataset| view! { <BuildPyramidAction dataset=dataset/> })}
                                    <button class="plain-button" on:click=move |_| {
                                        if let Some(name) = session.dataset.get_untracked() { session.close_tab(name); }
                                    }>"Close dataset"</button>
                                </Show>
                            </div>
                        </Show>
                        </div>
                    </Show>
                }><PlatesPage/></Show>
                }><AnalysisPage/></Show>
            }>
                <JobsPage/>
            </Show>
        </div>
    }
}

#[component]
fn AnalysisPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <main class="plates-page analysis-page">
            <Show when=move || session.selected_collection.get().is_some() fallback=move || view! {
                <div class="analysis-catalog">
                    <header class="plates-header">
                        <div><h1>"Analysis"</h1><p>"Explore measurements and embeddings across image datasets."</p></div>
                        <button class="plain-button" on:click=move |_| session.show_analysis()>"Refresh list"</button>
                    </header>
                    <Show when=move || !session.collections.get().is_empty()>
                        <div class="analysis-table-wrap">
                            <table class="analysis-catalog-table">
                                <thead><tr>
                                    <th>"Analysis"</th>
                                    <th class="numeric">"Observations"</th>
                                    <th class="numeric">"Datasets"</th>
                                    <th class="numeric">"Embeddings"</th>
                                    <th>"Created"</th>
                                </tr></thead>
                                <tbody>
                                    <For each=move || session.collections.get() key=|item| item.id.0.clone() children=move |item| {
                                        let id = item.id.0.clone();
                                        let keyboard_id = id.clone();
                                        view! { <tr tabindex="0" role="link" on:click=move |_| session.open_collection(id.clone())
                                            on:keydown=move |event| if matches!(event.key().as_str(), "Enter" | " ") {
                                                event.prevent_default();
                                                session.open_collection(keyboard_id.clone());
                                            }>
                                            <td><strong>{item.display_name}</strong><small>{item.id.0}</small></td>
                                            <td class="numeric">{item.observation_count}</td>
                                            <td class="numeric">{item.source_count}</td>
                                            <td class="numeric">{item.embedding_count}</td>
                                            <td>{format_job_timestamp(item.created_at_ms)}</td>
                                        </tr> }
                                    }/>
                                </tbody>
                            </table>
                        </div>
                    </Show>
                    <Show when=move || session.collections.get().is_empty()>
                        <div class="plates-empty">"No cross-dataset analysis collections were found under the configured analysis roots."</div>
                    </Show>
                </div>
            }>
                {move || session.selected_collection.get().map(|collection| {
                    let has_embeddings = !collection.embeddings.is_empty();
                    let embedding_names = StoredValue::new(collection.embeddings.iter().map(|embedding| embedding.display_name.clone()).collect::<Vec<_>>().join(", "));
                    view! {
                    <section class="analysis-workspace">
                        <header class="analysis-workspace-header">
                            <button class="plain-button" on:click=move |_| {
                                session.selected_collection.set(None);
                                session.analysis_embedding.set(None);
                                session.analysis_selected_object.set(None);
                            }>"All analyses"</button>
                            <div class="analysis-heading"><h2>{collection.display_name.clone()}</h2><span>{format!("{} observations · {} datasets", collection.observation_count, collection.sources.len())}</span></div>
                            <button class="plain-button" on:click=move |_| session.refresh_analysis_metadata()>"Refresh image metadata"</button>
                            <button class="plain-button" on:click=move |_| session.show_analysis()>"Refresh"</button>
                        </header>
                        <div class="analysis-split">
                            <section class="analysis-pane analysis-embedding-pane">
                                <header class="analysis-pane-heading"><h3>"Embedding"</h3><span>{move || embedding_names.get_value()}</span></header>
                                <Show when=move || has_embeddings fallback=|| view! { <p>"This collection has no embedding."</p> }>
                                    <AnalysisProjectionControls/>
                                    <AnalysisControls/>
                                    <div class="analysis-plot-area">
                                        <Show when=move || session.analysis_scree_open.get() fallback=move || view! {
                                            <Show when=move || !session.analysis_embedding_loading.get() fallback=|| view! { <div class="analysis-loading"><span class="busy">"●"</span>" Loading embedding…"</div> }>
                                                <EmbeddingCanvas/>
                                            </Show>
                                        }>
                                            <AnalysisScreePlot/>
                                        </Show>
                                    </div>
                                </Show>
                            </section>
                            <section class="analysis-pane analysis-source-pane">
                                <header class="analysis-pane-heading"><h3>"Source image"</h3></header>
                                <div class="source-object-content"><SourceObjectPane/></div>
                            </section>
                        </div>
                    </section>
                }})}
            </Show>
        </main>
    }
}

#[component]
fn AnalysisProjectionControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="analysis-projection-stack">
        {move || session.selected_collection.get().and_then(|collection| collection.embeddings.first().cloned()).map(|embedding| {
            let columns = embedding.coordinate_columns.clone();
            let can_3d = columns.len() >= 3;
            let diagnostics = embedding.diagnostics.clone().or_else(|| {
                let values = embedding.parameters.as_ref()?.get("explainedVarianceRatio")?.as_array()?
                    .iter().filter_map(serde_json::Value::as_f64).collect::<Vec<_>>();
                (!values.is_empty()).then_some(newvolim_protocol::CollectionEmbeddingDiagnostics {
                    explained_variance_ratio: values,
                    preprocessing_only: false,
                })
            });
            let has_diagnostics = diagnostics.is_some();
            view! {
                <div class="analysis-projection-controls">
                    <div class="analysis-view-buttons">
                        <button class:active=move || !session.analysis_embedding_3d.get() && !session.analysis_scree_open.get() on:click=move |_| { session.analysis_scree_open.set(false); session.set_analysis_projection(false, None, None); }>"2D"</button>
                        <button disabled=!can_3d class:active=move || session.analysis_embedding_3d.get() && !session.analysis_scree_open.get() on:click=move |_| { session.analysis_scree_open.set(false); session.set_analysis_projection(true, None, None); }>"3D"</button>
                        <Show when=move || has_diagnostics>
                            <button class:active=move || session.analysis_scree_open.get() on:click=move |_|session.analysis_scree_open.set(true)>"Scree"</button>
                        </Show>
                    </div>
                    <For each=move || {
                        let count=if session.analysis_scree_open.get(){0}else if session.analysis_embedding_3d.get(){3}else{2};
                        (0..count).collect::<Vec<_>>()
                    } key=|index|*index children={let columns=columns.clone(); move |index| {
                        let axis_name=match index {0=>"X:",1=>"Y:",_=>"Z:"};
                        let options=columns.clone();
                        view! { <label>{axis_name}<select on:change=move |ev|session.set_analysis_projection(session.analysis_embedding_3d.get_untracked(),Some(index),Some(event_target_value(&ev)))>
                            {options.into_iter().map(|column|{let selected_column=column.clone();let label=column.clone();view!{<option value=column prop:selected=move||session.analysis_embedding_axes.get().get(index)==Some(&selected_column)>{label}</option>}}).collect_view()}
                        </select></label> }
                    }}/>
                    <Show when=move || session.analysis_embedding_3d.get() && !session.analysis_scree_open.get()>
                        <button class="plain-button" on:click=move |_|session.analysis_embedding_camera.set([0.65,-0.45,1.0])>"Reset view"</button>
                    </Show>
                </div>
            }
        })}
        </div>
    }
}

/// One histogram per color category, shown in place of the total histogram while splitting.
#[component]
fn AnalysisGroupedHistograms() -> impl IntoView {
    let session = expect_context::<Session>();
    move || session.analysis_grouped_histogram.get().map(|histogram| {
        let maximum_count = histogram.groups.iter().flat_map(|group| group.counts.iter()).copied().max().unwrap_or(1).max(1) as f64;
        view! {
            <div class="analysis-grouped-histograms">
                {histogram.groups.into_iter().map(|group| {
                    let width = 240.0 / group.counts.len().max(1) as f64;
                    let bars = group.counts.iter().enumerate().map(|(index, count)| {
                        let height = *count as f64 / maximum_count * 38.0;
                        view! { <rect x=index as f64 * width y=40.0-height width=width.max(0.5) height=height/> }
                    }).collect_view();
                    let color = group.color_srgb;
                    view! {
                        <div class="analysis-grouped-histogram">
                            <header><i style=format!("background:rgb({},{},{})", color[0], color[1], color[2])></i><strong>{group.display_name}</strong><small>{group.matching_count}</small></header>
                            <svg viewBox="0 0 240 42" preserveAspectRatio="none" style=format!("color:rgb({},{},{})", color[0], color[1], color[2])>{bars}</svg>
                        </div>
                    }
                }).collect_view()}
            </div>
        }
    })
}

#[component]
fn AnalysisScreePlot() -> impl IntoView {
    let session = expect_context::<Session>();
    let show_cumulative = RwSignal::new(false);
    move || {
        let diagnostics = session
            .selected_collection
            .get()
            .and_then(|collection| collection.embeddings.first().cloned())
            .and_then(|embedding| {
                embedding.diagnostics.or_else(|| {
                    let values = embedding
                        .parameters?
                        .get("explainedVarianceRatio")?
                        .as_array()?
                        .iter()
                        .filter_map(serde_json::Value::as_f64)
                        .collect::<Vec<_>>();
                    (!values.is_empty()).then_some(
                        newvolim_protocol::CollectionEmbeddingDiagnostics {
                            explained_variance_ratio: values,
                            preprocessing_only: false,
                        },
                    )
                })
            });
        let Some(diagnostics) = diagnostics else {
            return view! { <div class="analysis-loading">"No explained-variance data are available for this embedding."</div> }.into_any();
        };
        let values = diagnostics.explained_variance_ratio;
        let count = values.len().max(1);
        let chart_left = 58.0;
        let chart_right = 682.0;
        let chart_top = 24.0;
        let chart_bottom = 356.0;
        let chart_width = chart_right - chart_left;
        let chart_height = chart_bottom - chart_top;
        let bar_width = chart_width / count as f64;
        let cumulative_shown = show_cumulative.get();
        // Without the cumulative line the axis only needs to reach the largest component, rounded
        // up to a 5% step so the ticks stay readable.
        let y_max = if cumulative_shown {
            1.0
        } else {
            let largest = values.iter().copied().fold(0.0_f64, f64::max).clamp(0.0, 1.0);
            ((largest * 20.0).ceil() / 20.0).max(0.05)
        };
        let bars = values.iter().enumerate().map(|(index, value)| {
            let height = value.clamp(0.0, 1.0) / y_max * chart_height;
            view! {
                <rect class="scree-bar" x=chart_left + index as f64 * bar_width + 0.5 y=chart_bottom-height width=(bar_width-1.0).max(1.0) height=height>
                    <title>{format!("Component {} · {:.3}%", index + 1, value * 100.0)}</title>
                </rect>
            }
        }).collect_view();
        let mut cumulative = 0.0;
        let cumulative_points = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                cumulative = (cumulative + value).clamp(0.0, 1.0);
                format!(
                    "{:.2},{:.2}",
                    chart_left + (index as f64 + 0.5) * bar_width,
                    chart_bottom - cumulative * chart_height
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let y_ticks = (0..=4).map(|index| {
            let fraction = index as f64 / 4.0;
            let y = chart_bottom - fraction * chart_height;
            let percent = fraction * y_max * 100.0;
            let label = if percent.fract().abs() < 1e-6 { format!("{percent:.0}%") } else { format!("{percent:.2}%") };
            view! {
                <g class="scree-axis-tick"><line x1=chart_left x2=chart_right y1=y y2=y/><text x=chart_left-8.0 y=y+4.0 text-anchor="end">{label}</text></g>
            }
        }).collect_view();
        let label_step = ((count as f64) / 10.0).ceil().max(1.0) as usize;
        let x_ticks = (0..count).filter(|index| index % label_step == 0 || index + 1 == count).map(|index| {
            let x = chart_left + (index as f64 + 0.5) * bar_width;
            view! { <g class="scree-axis-tick"><line x1=x x2=x y1=chart_bottom y2=chart_bottom+5.0/><text x=x y=chart_bottom+20.0 text-anchor="middle">{index+1}</text></g> }
        }).collect_view();
        view! {
            <div class="analysis-scree analysis-scree-main">
                <header><strong>{if diagnostics.preprocessing_only { "PCA preprocessing variance" } else { "Explained variance" }}</strong><span><i class="scree-bar-key"></i>"Per component"
                    <label class="scree-cumulative-toggle"><input type="checkbox" prop:checked=cumulative_shown on:change=move |ev| show_cumulative.set(event_target_checked(&ev))/><i class="scree-line-key"></i>"Cumulative"</label></span></header>
                <svg viewBox="0 0 720 400" preserveAspectRatio="xMidYMid meet" role="img" aria-label="Scree plot of explained variance by component">
                    {y_ticks}
                    <line class="scree-axis" x1=chart_left x2=chart_left y1=chart_top y2=chart_bottom/>
                    <line class="scree-axis" x1=chart_left x2=chart_right y1=chart_bottom y2=chart_bottom/>
                    {bars}
                    {cumulative_shown.then(|| view! { <polyline class="scree-cumulative" points=cumulative_points/> })}
                    {x_ticks}
                    <text class="scree-axis-title" x=(chart_left+chart_right)/2.0 y="394" text-anchor="middle">"Principal component"</text>
                    <text class="scree-axis-title" transform="translate(15 190) rotate(-90)" text-anchor="middle">"Explained variance"</text>
                </svg>
            </div>
        }.into_any()
    }
}

#[component]
fn AnalysisControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let minimum = RwSignal::new(String::new());
    let maximum = RwSignal::new(String::new());
    Effect::new(move |_| {
        if let Some(histogram) = session.analysis_histogram.get() {
            let selected = session
                .analysis_predicates
                .get()
                .into_iter()
                .find(|predicate| predicate.column == histogram.column);
            let range = selected
                .map(|predicate| [predicate.minimum, predicate.maximum])
                .unwrap_or(histogram.range);
            minimum.set(format!("{:.5}", range[0]));
            maximum.set(format!("{:.5}", range[1]));
        }
    });
    view! {
        <div class="analysis-controls">
            {move || session.selected_collection.get().map(|collection| {
                let numeric = collection.columns.iter().filter(|column| {
                    matches!(column.role, CollectionColumnRole::Measurement | CollectionColumnRole::Classification | CollectionColumnRole::Population | CollectionColumnRole::Feature)
                        && !matches!(column.data_type, CollectionColumnType::String | CollectionColumnType::Categorical)
                }).cloned().collect::<Vec<_>>();
                let range_columns = numeric.clone();
                let metadata = collection.columns.iter().filter(|column| {
                    column.scope == CollectionColumnScope::Dataset
                        && matches!(column.data_type, CollectionColumnType::Categorical | CollectionColumnType::Boolean | CollectionColumnType::Float | CollectionColumnType::SignedInteger | CollectionColumnType::UnsignedInteger)
                }).cloned().collect::<Vec<_>>();
                view! {
                    <label>"Measure:"
                        <select on:change=move |event| { session.load_analysis_histogram(event_target_value(&event)); session.save_analysis_workspace(); }>
                            {range_columns.into_iter().map(|column| {
                                let selected = session.analysis_histogram_column.get_untracked().as_deref() == Some(&column.name);
                                view! { <option value=column.name.clone() prop:selected=selected>{column.name.clone()}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <label>"Color:"
                        <select on:change=move |event| {
                            let value = event_target_value(&event);
                            session.analysis_color_column.set((!value.is_empty()).then_some(value));
                            session.refresh_analysis_split_histograms();
                            session.refresh_analysis_query();
                            session.save_analysis_workspace();
                        }>
                            <option value="" prop:selected=move || session.analysis_color_column.get().is_none()>"Single color"</option>
                            <optgroup label="Image metadata">
                                {metadata.into_iter().map(|column| {
                                    let value = column.name.clone();
                                    let selected_value = value.clone();
                                    view! { <option value=value prop:selected=move || session.analysis_color_column.get().as_deref() == Some(selected_value.as_str())>{column.display_name.unwrap_or(column.name)}</option> }
                                }).collect_view()}
                            </optgroup>
                            <optgroup label="Object measurements">
                                {numeric.into_iter().map(|column| {
                                    let value = column.name.clone();
                                    let selected_value = value.clone();
                                    view! { <option value=value prop:selected=move || session.analysis_color_column.get().as_deref() == Some(selected_value.as_str())>{column.display_name.unwrap_or(column.name)}</option> }
                                }).collect_view()}
                            </optgroup>
                        </select>
                    </label>
                }
            })}
            {move || {
                let column = session.analysis_split_color_column();
                let available = column.is_some();
                let title = match column {
                    Some(column) => format!("Show one histogram per {} category; stays on when the measure or color changes", column.display_name.unwrap_or(column.name)),
                    None => "Choose a color with 2 to 12 categories to split by".to_owned(),
                };
                view! {
                    <label class="analysis-split-toggle" class:disabled=!available title=title>
                        <input type="checkbox" disabled=!available prop:checked=move || session.analysis_split_histograms.get()
                            on:change=move |ev| {
                                session.analysis_split_histograms.set(event_target_checked(&ev));
                                session.refresh_analysis_split_histograms();
                            }/>
                        {move || if session.analysis_grouped_histogram_loading.get() { "Splitting…" } else { "Split histograms by color" }}
                    </label>
                }
            }}
            {move || session.analysis_histogram.get().map(|histogram| {
                let maximum_count = histogram.counts.iter().copied().max().unwrap_or(1).max(1) as f64;
                let width = 240.0 / histogram.counts.len().max(1) as f64;
                let bars = histogram.counts.iter().enumerate().map(|(index, count)| {
                    let height = *count as f64 / maximum_count * 54.0;
                    view! { <rect x=index as f64 * width y=56.0-height width=width.max(0.5) height=height/> }
                }).collect_view();
                let column = histogram.column.clone();
                let apply_column = column.clone();
                view! {
                    <div class="analysis-histogram">
                        // While splitting, the per-category histograms take the place of the total one.
                        {move || if session.analysis_split_histograms.get() && session.analysis_split_color_column().is_some() {
                            view! { <AnalysisGroupedHistograms/> }.into_any()
                        } else {
                            view! { <svg viewBox="0 0 240 58" preserveAspectRatio="none">{bars.clone()}</svg> }.into_any()
                        }}
                        <div class="analysis-range">
                            <input type="number" step="any" prop:value=move || minimum.get() on:input=move |event| minimum.set(event_target_value(&event))/>
                            <span>"to"</span>
                            <input type="number" step="any" prop:value=move || maximum.get() on:input=move |event| maximum.set(event_target_value(&event))/>
                            <button on:click=move |_| {
                                if let (Ok(low), Ok(high)) = (minimum.get_untracked().parse(), maximum.get_untracked().parse()) {
                                    session.set_analysis_range(apply_column.clone(), Some([low, high]));
                                }
                            }>"Apply gate"</button>
                            <button class="plain-button" on:click=move |_| session.set_analysis_range(column.clone(), None)>"Clear"</button>
                        </div>
                        <small>{format!("{} matching · {} missing · {} total", histogram.matching_count, histogram.missing_count, histogram.total_count)}</small>
                    </div>
                }
            })}
            <Show when=move || !session.analysis_predicates.get().is_empty()>
                <div class="analysis-active-gates">
                    <span>"Active gates"</span>
                    <For each=move || session.analysis_predicates.get() key=|predicate| predicate.column.clone() children=|predicate| view! {
                        <code>{format!("{} [{:.4}, {:.4}]", predicate.column, predicate.minimum, predicate.maximum)}</code>
                    }/>
                    <button class="plain-button" on:click=move |_| {
                        session.analysis_predicates.set(Vec::new());
                        session.refresh_analysis_query();
                        if let Some(column) = session.analysis_histogram_column.get_untracked() { session.load_analysis_histogram(column); }
                        session.save_analysis_workspace();
                    }>"Clear all"</button>
                </div>
            </Show>
            {move || session.analysis_embedding.get().and_then(|sample| match &sample.color_encoding {
                Some(CollectionColorEncoding::Categorical { categories }) => Some(view! {
                    <div class="analysis-color-legend">
                        {categories.iter().map(|category| view! {
                            <span><i style=format!("background:rgb({},{},{})", category.color_srgb[0], category.color_srgb[1], category.color_srgb[2])></i>{format!("{} ({})", category.display_name, category.count)}</span>
                        }).collect_view()}
                    </div>
                }),
                _ => None,
            })}
        </div>
    }
}

#[derive(Clone, Copy)]
struct EmbeddingCanvasTransform {
    min: [f32; 2],
    scale: [f32; 2],
    size: [f64; 2],
}

#[derive(Clone, Copy)]
struct Embedding3dTransform {
    center: [f32; 3],
    scale: f64,
    size: [f64; 2],
    camera: [f64; 3],
}

impl Embedding3dTransform {
    fn point(self, coordinates: &[f32]) -> Option<[f64; 2]> {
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
enum EmbeddingProjector {
    TwoD(EmbeddingCanvasTransform),
    ThreeD(Embedding3dTransform),
}

impl EmbeddingProjector {
    fn point(self, coordinates: &[f32]) -> Option<[f64; 2]> {
        match self {
            Self::TwoD(transform) => transform.point(coordinates),
            Self::ThreeD(transform) => transform.point(coordinates),
        }
    }
}

impl EmbeddingCanvasTransform {
    fn point(self, coordinates: &[f32]) -> Option<[f64; 2]> {
        let [x, y] = *coordinates.first_chunk::<2>()?;
        Some([
            10.0 + f64::from((x - self.min[0]) * self.scale[0]) * (self.size[0] - 20.0),
            self.size[1]
                - 10.0
                - f64::from((y - self.min[1]) * self.scale[1]) * (self.size[1] - 20.0),
        ])
    }

    fn coordinate(self, point: [f64; 2]) -> [f64; 2] {
        let x_fraction = ((point[0] - 10.0) / (self.size[0] - 20.0).max(1.0)).clamp(0.0, 1.0);
        let y_fraction =
            ((self.size[1] - 10.0 - point[1]) / (self.size[1] - 20.0).max(1.0)).clamp(0.0, 1.0);
        [
            f64::from(self.min[0]) + x_fraction / f64::from(self.scale[0]),
            f64::from(self.min[1]) + y_fraction / f64::from(self.scale[1]),
        ]
    }
}

fn embedding_transform(
    sample: &EmbeddingSample,
    size: [f64; 2],
) -> Option<EmbeddingCanvasTransform> {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for point in &sample.points {
        let [x, y] = *point.coordinates.first_chunk::<2>()?;
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        min[0] = min[0].min(x);
        min[1] = min[1].min(y);
        max[0] = max[0].max(x);
        max[1] = max[1].max(y);
    }
    min[0].is_finite().then_some(EmbeddingCanvasTransform {
        min,
        scale: [
            1.0 / (max[0] - min[0]).max(f32::EPSILON),
            1.0 / (max[1] - min[1]).max(f32::EPSILON),
        ],
        size,
    })
}

fn embedding_3d_transform(
    sample: &EmbeddingSample,
    size: [f64; 2],
    camera: [f64; 3],
) -> Option<Embedding3dTransform> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in &sample.points {
        let [x, y, z] = *point.coordinates.first_chunk::<3>()?;
        for (axis, value) in [x, y, z].into_iter().enumerate() {
            if value.is_finite() {
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
        }
    }
    if min.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let extent = (0..3)
        .map(|axis| f64::from(max[axis] - min[axis]))
        .fold(f64::EPSILON, f64::max);
    Some(Embedding3dTransform {
        center: std::array::from_fn(|axis| (min[axis] + max[axis]) * 0.5),
        scale: size[0].min(size[1]) * 0.78 / extent,
        size,
        camera,
    })
}

fn embedding_projector(
    sample: &EmbeddingSample,
    size: [f64; 2],
    view_3d: bool,
    camera: [f64; 3],
) -> Option<EmbeddingProjector> {
    if view_3d {
        embedding_3d_transform(sample, size, camera).map(EmbeddingProjector::ThreeD)
    } else {
        embedding_transform(sample, size).map(EmbeddingProjector::TwoD)
    }
}

fn draw_embedding_3d_axes(
    context: &web_sys::CanvasRenderingContext2d,
    sample: &EmbeddingSample,
    transform: Embedding3dTransform,
) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in &sample.points {
        let Some(values) = point.coordinates.first_chunk::<3>() else {
            continue;
        };
        for axis in 0..3 {
            if values[axis].is_finite() {
                min[axis] = min[axis].min(values[axis]);
                max[axis] = max[axis].max(values[axis]);
            }
        }
    }
    if min.iter().any(|value| !value.is_finite()) {
        return;
    }
    let Some(origin) = transform.point(&min) else {
        return;
    };
    let colors = ["#ef6a6a", "#72d38b", "#62a9ff"];
    context.set_font("11px system-ui, sans-serif");
    context.set_text_baseline("middle");
    for axis in 0..3 {
        let mut endpoint_values = min;
        endpoint_values[axis] = max[axis];
        let Some(endpoint) = transform.point(&endpoint_values) else {
            continue;
        };
        context.begin_path();
        context.move_to(origin[0], origin[1]);
        context.line_to(endpoint[0], endpoint[1]);
        context.set_stroke_style_str(colors[axis]);
        context.set_line_width(1.4);
        context.stroke();
        let dx = endpoint[0] - origin[0];
        let dy = endpoint[1] - origin[1];
        let length = dx.hypot(dy).max(1.0);
        let normal = [-dy / length, dx / length];
        for tick in 0..=4 {
            let fraction = tick as f64 / 4.0;
            let at = [origin[0] + dx * fraction, origin[1] + dy * fraction];
            context.begin_path();
            context.move_to(at[0] - normal[0] * 3.0, at[1] - normal[1] * 3.0);
            context.line_to(at[0] + normal[0] * 3.0, at[1] + normal[1] * 3.0);
            context.stroke();
            if tick == 0 || tick == 2 || tick == 4 {
                let value = f64::from(min[axis]) + fraction * f64::from(max[axis] - min[axis]);
                context.set_fill_style_str("#c4cad8");
                let _ = context.fill_text(
                    &format_gate_axis_value(value, f64::from(max[axis] - min[axis])),
                    at[0] + normal[0] * 10.0,
                    at[1] + normal[1] * 10.0,
                );
            }
        }
        context.set_fill_style_str(colors[axis]);
        context.set_font("bold 12px system-ui, sans-serif");
        let label = sample
            .coordinate_columns
            .get(axis)
            .map(String::as_str)
            .unwrap_or(["X", "Y", "Z"][axis]);
        let _ = context.fill_text(
            label,
            endpoint[0] + normal[0] * 14.0,
            endpoint[1] + normal[1] * 14.0,
        );
        context.set_font("11px system-ui, sans-serif");
    }
}

fn nearest_embedding_point(
    sample: &EmbeddingSample,
    transform: EmbeddingProjector,
    target: [f64; 2],
) -> Option<(f64, EmbeddingPoint)> {
    sample
        .points
        .iter()
        .filter_map(|point| {
            let at = transform.point(&point.coordinates)?;
            let distance = (at[0] - target[0]).powi(2) + (at[1] - target[1]).powi(2);
            Some((distance, point.clone()))
        })
        .min_by(|left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .filter(|(distance, _)| *distance <= 144.0)
}

#[component]
fn EmbeddingCanvas() -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let hovered = RwSignal::new(None::<EmbeddingPoint>);
    let drag_start = StoredValue::new(None::<[f64; 2]>);
    let drag_additive = StoredValue::new(false);
    let drag_current = RwSignal::new(None::<[f64; 2]>);
    let camera_drag = StoredValue::new(None::<([f64; 2], [f64; 3])>);
    Effect::new(move |_| {
        let sample = session.analysis_embedding.get();
        let selected_points = session.analysis_selected_objects.get();
        let hovered_point = hovered.get();
        let current_drag = drag_current.get();
        let view_3d = session.analysis_embedding_3d.get();
        let camera = session.analysis_embedding_camera.get();
        let _ = session.layout_tick.get();
        let (Some(sample), Some(canvas)) = (sample, canvas_ref.get()) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let size = [rect.width().max(1.0), rect.height().max(1.0)];
        let dpr = window().device_pixel_ratio().max(0.5);
        canvas.set_width((size[0] * dpr).round() as u32);
        canvas.set_height((size[1] * dpr).round() as u32);
        let Some(context) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        else {
            return;
        };
        let _ = context.scale(dpr, dpr);
        context.set_fill_style_str("#10131a");
        context.fill_rect(0.0, 0.0, size[0], size[1]);
        let Some(transform) = embedding_projector(&sample, size, view_3d, camera) else {
            return;
        };
        let color_range = sample
            .points
            .iter()
            .filter_map(|point| point.color_value)
            .fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], value| {
                [low.min(value), high.max(value)]
            });
        let category_colors = match &sample.color_encoding {
            Some(CollectionColorEncoding::Categorical { categories }) => Some(
                categories
                    .iter()
                    .map(|category| category.color_srgb)
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        };
        // A stable permutation prevents a source that happens to occur later in storage order
        // from systematically painting over every other source. A power-of-two affine
        // permutation is O(n), allocation-free, and remains unchanged while the camera moves.
        let permutation_size = sample.points.len().max(1).next_power_of_two();
        let permutation_mask = permutation_size - 1;
        for slot in 0..permutation_size {
            let index = slot.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) & permutation_mask;
            let Some(point) = sample.points.get(index) else {
                continue;
            };
            let Some(at) = transform.point(&point.coordinates) else {
                continue;
            };
            if let Some(color) = point
                .color_category
                .and_then(|index| category_colors.as_ref()?.get(index as usize))
                .copied()
            {
                context
                    .set_fill_style_str(&format!("rgb({}, {}, {})", color[0], color[1], color[2]));
            } else if let Some(value) = point.color_value.filter(|_| color_range[0].is_finite()) {
                let fraction = ((value - color_range[0])
                    / (color_range[1] - color_range[0]).max(f64::EPSILON))
                .clamp(0.0, 1.0);
                context.set_fill_style_str(&format!(
                    "rgb({:.0}, {:.0}, {:.0})",
                    255.0 * fraction,
                    110.0,
                    255.0 * (1.0 - fraction)
                ));
            } else {
                context.set_fill_style_str("rgba(95, 190, 255, 0.68)");
            }
            context.fill_rect(at[0] - 1.5, at[1] - 1.5, 3.0, 3.0);
        }
        if let EmbeddingProjector::ThreeD(transform_3d) = transform {
            draw_embedding_3d_axes(&context, &sample, transform_3d);
        }
        for (index, selected) in selected_points.iter().enumerate() {
            if let Some(at) = transform.point(&selected.coordinates) {
                context.begin_path();
                let _ = context.arc(at[0], at[1], 7.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str(if index + 1 == selected_points.len() {
                    "#ffffff"
                } else {
                    "#ffd166"
                });
                context.set_line_width(2.5);
                context.stroke();
            }
        }
        if let Some(hovered_point) = hovered_point {
            if let Some(at) = transform.point(&hovered_point.coordinates) {
                context.begin_path();
                let _ = context.arc(at[0], at[1], 5.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#ffdc73");
                context.set_line_width(1.5);
                context.stroke();
            }
        }
        if let (Some(start), Some(current)) = (drag_start.get_value(), current_drag) {
            context.set_stroke_style_str("#ffdc73");
            context.set_line_width(1.5);
            context.stroke_rect(
                start[0].min(current[0]),
                start[1].min(current[1]),
                (current[0] - start[0]).abs(),
                (current[1] - start[1]).abs(),
            );
        }
    });
    let select = move |event: web_sys::PointerEvent| {
        let (Some(sample), Some(canvas)) = (
            session.analysis_embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_projector(
            &sample,
            [rect.width(), rect.height()],
            session.analysis_embedding_3d.get_untracked(),
            session.analysis_embedding_camera.get_untracked(),
        ) else {
            return;
        };
        let target = [
            event.client_x() as f64 - rect.left(),
            event.client_y() as f64 - rect.top(),
        ];
        if let Some((distance, point)) = nearest_embedding_point(&sample, transform, target) {
            let _ = distance;
            session.select_analysis_point(point, event.shift_key());
        }
    };
    let pointer_position = move |event: &web_sys::PointerEvent| {
        let canvas: web_sys::HtmlCanvasElement = canvas_ref.get_untracked()?.clone();
        let rect = canvas.get_bounding_client_rect();
        Some([
            event.client_x() as f64 - rect.left(),
            event.client_y() as f64 - rect.top(),
        ])
    };
    let hover = move |event: web_sys::PointerEvent| {
        if let Some((start, initial)) = camera_drag.get_value() {
            let Some(current) = pointer_position(&event) else {
                return;
            };
            session.analysis_embedding_camera.set([
                initial[0] + (current[0] - start[0]) * 0.008,
                (initial[1] + (current[1] - start[1]) * 0.008).clamp(-1.5, 1.5),
                initial[2],
            ]);
            drag_current.set(Some(current));
            return;
        }
        if drag_start.get_value().is_some() {
            drag_current.set(pointer_position(&event));
            return;
        }
        let (Some(sample), Some(canvas)) = (
            session.analysis_embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_projector(
            &sample,
            [rect.width(), rect.height()],
            session.analysis_embedding_3d.get_untracked(),
            session.analysis_embedding_camera.get_untracked(),
        ) else {
            return;
        };
        hovered.set(
            nearest_embedding_point(
                &sample,
                transform,
                [
                    event.client_x() as f64 - rect.left(),
                    event.client_y() as f64 - rect.top(),
                ],
            )
            .map(|(_, point)| point),
        );
    };
    let pointer_down = move |event: web_sys::PointerEvent| {
        let position = pointer_position(&event);
        drag_current.set(position);
        if session.analysis_embedding_3d.get_untracked() {
            if let Some(position) = position {
                camera_drag.set_value(Some((
                    position,
                    session.analysis_embedding_camera.get_untracked(),
                )));
            }
        } else {
            drag_start.set_value(position);
        }
        drag_additive.set_value(event.shift_key());
        if let Some(target) = event
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(event.pointer_id());
        }
    };
    let pointer_up = move |event: web_sys::PointerEvent| {
        if let Some((start, _)) = camera_drag.get_value() {
            let end = pointer_position(&event).unwrap_or(start);
            camera_drag.set_value(None);
            drag_current.set(None);
            if (end[0] - start[0]).hypot(end[1] - start[1]) < 5.0 {
                select(event);
            }
            return;
        }
        let Some(start) = drag_start.get_value() else {
            return;
        };
        let end = pointer_position(&event).unwrap_or(start);
        drag_start.set_value(None);
        drag_current.set(None);
        if (end[0] - start[0]).hypot(end[1] - start[1]) < 5.0 {
            select(event);
            return;
        }
        let (Some(sample), Some(canvas)) = (
            session.analysis_embedding.get_untracked(),
            canvas_ref.get_untracked(),
        ) else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let Some(transform) = embedding_transform(&sample, [rect.width(), rect.height()]) else {
            return;
        };
        let Some([x_column, y_column]) = sample.coordinate_columns.first_chunk::<2>() else {
            return;
        };
        let first = transform.coordinate(start);
        let second = transform.coordinate(end);
        session.set_analysis_embedding_rectangle(
            x_column.clone(),
            y_column.clone(),
            [first[0], second[0]],
            [first[1], second[1]],
            drag_additive.get_value(),
        );
    };
    let wheel = move |event: web_sys::WheelEvent| {
        if !session.analysis_embedding_3d.get_untracked() {
            return;
        }
        event.prevent_default();
        let factor = (-event.delta_y() * 0.001).exp();
        session
            .analysis_embedding_camera
            .update(|camera| camera[2] = (camera[2] * factor).clamp(0.15, 12.0));
    };
    view! {
        <div class="embedding-canvas-wrap">
            <canvas class="embedding-canvas" class:three-d=move||session.analysis_embedding_3d.get() node_ref=canvas_ref on:pointerdown=pointer_down on:pointermove=hover on:pointerup=pointer_up on:wheel=wheel on:pointercancel=move |_| { drag_start.set_value(None); camera_drag.set_value(None); drag_current.set(None); } on:pointerleave=move |_| hovered.set(None)></canvas>
            <span class="embedding-count">{move || session.analysis_embedding.get().map(|sample| {
                format!("{} shown of {}", sample.points.len(), sample.total_count)
            }).unwrap_or_default()}</span>
            {move || hovered.get().map(|point| view! { <span class="embedding-hover">{format!("{} · {}", point.object.dataset_id.0, point.object.object_id)}</span> })}
            <span class="embedding-gate-hint">{move||if session.analysis_embedding_3d.get(){"Drag to orbit · wheel zoom"}else{"Drag to gate · Shift keeps other gates"}}</span>
        </div>
    }
}

#[component]
fn ProgressiveImageLayer(
    resource_key: Callback<(), DatasetResourceKey>,
    active: RwSignal<Option<SliceTileSet>>,
    committed: RwSignal<Option<SliceTileSet>>,
    pending: RwSignal<HashSet<String>>,
    epoch: RwSignal<u64>,
    progressive: RwSignal<bool>,
    tile_transform: Callback<usize, String>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="slice-tile-layer previous" style:transform=move || committed.get()
            .map(|set| tile_transform.run(set.level)).unwrap_or_default()
            style:opacity=move || if pending.get().is_empty() { "0" } else { "1" }>
            <For each=move || committed.get().map(|set| set.tiles).unwrap_or_default()
                key=|tile| tile.src.clone() children=|tile| view! {
                <img class="slice-tile loaded" src=tile.src draggable="false"
                    style:left=format!("{}px", tile.source_x) style:top=format!("{}px", tile.source_y)
                    style:width=format!("{}px", tile.source_width) style:height=format!("{}px", tile.source_height)/>
            }/>
        </div>
        <div class="slice-tile-layer active" style:transform=move || active.get()
            .map(|set| tile_transform.run(set.level)).unwrap_or_default()
            style:opacity=move || if progressive.get() || pending.get().is_empty() { "1" } else { "0" }>
            <For each=move || { let current = epoch.get(); active.get().map(|set| set.tiles.into_iter().map(|tile| (current, tile)).collect::<Vec<_>>()).unwrap_or_default() }
                key=|(tile_epoch, tile): &(u64, SliceTilePlacement)| (*tile_epoch, tile.src.clone()) children=move |(tile_epoch, tile)| {
                let src = tile.src.clone();
                let key = resource_key.run(());
                let loaded = RwSignal::new(session.image_resources.with_value(|pool| pool.tile_loaded(&key, &src)));
                view! { <img class="slice-tile" class:loaded=move || loaded.get() src=tile.src draggable="false"
                    on:load=move |_| {
                        loaded.set(true);
                        session.image_resources.update_value(|pool| pool.mark_tile_loaded(&key, src.clone()));
                        if epoch.get_untracked() != tile_epoch { return; }
                        let mut complete = false;
                        pending.update(|missing| if missing.remove(&src) { complete = missing.is_empty(); });
                        if complete { committed.set(active.get_untracked()); }
                    }
                    style:left=format!("{}px", tile.source_x) style:top=format!("{}px", tile.source_y)
                    style:width=format!("{}px", tile.source_width) style:height=format!("{}px", tile.source_height)/> }
            }/>
        </div>
    }
}

fn analysis_channel_key(channel: &ChannelSummary) -> Option<String> {
    channel
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_lowercase)
}

fn analysis_default_windows(layers: &[LayerChannelSummary]) -> HashMap<(u64, usize), [f64; 2]> {
    layers
        .iter()
        .flat_map(|layer| {
            layer.channels.iter().map(move |channel| {
                (
                    (layer.layer_id, channel.source_index),
                    [channel.window_start, channel.window_end],
                )
            })
        })
        .collect()
}

/// Carry an Analysis pane's display recipe to a different dataset without assuming that channel
/// indices have the same meaning. Named channels are matched by name. Index fallback is limited
/// to corresponding layers where at least one side is unnamed.
fn preserve_analysis_display(
    previous: &[LayerChannelSummary],
    previous_windows: &HashMap<(u64, usize), [f64; 2]>,
    mut next: Vec<LayerChannelSummary>,
) -> (Vec<LayerChannelSummary>, HashMap<(u64, usize), [f64; 2]>) {
    let mut next_windows = analysis_default_windows(&next);
    let next_layer_count = next.len();
    for (next_layer_index, next_layer) in next.iter_mut().enumerate() {
        let previous_layer = previous
            .iter()
            .find(|layer| layer.name == next_layer.name)
            .or_else(|| {
                (previous.len() == 1 && next_layer_count == 1)
                    .then(|| previous.first())
                    .flatten()
            })
            .or_else(|| {
                previous
                    .get(next_layer_index)
                    .filter(|_| next_layer.name.is_empty())
            });
        if let Some(previous_layer) = previous_layer {
            next_layer.visible = previous_layer.visible;
        }
        for next_channel in &mut next_layer.channels {
            let named_match = analysis_channel_key(next_channel).and_then(|key| {
                let mut matches = previous.iter().flat_map(|layer| {
                    layer
                        .channels
                        .iter()
                        .filter(|channel| analysis_channel_key(channel).as_deref() == Some(&key))
                        .map(move |channel| (layer, channel))
                });
                let found = matches.next()?;
                matches.next().is_none().then_some(found)
            });
            let index_match = previous_layer.and_then(|layer| {
                layer
                    .channels
                    .iter()
                    .find(|channel| channel.source_index == next_channel.source_index)
                    .filter(|channel| {
                        analysis_channel_key(next_channel).is_none()
                            || analysis_channel_key(channel).is_none()
                    })
                    .map(|channel| (layer, channel))
            });
            let Some((old_layer, old_channel)) = named_match.or(index_match) else {
                continue;
            };
            next_channel.enabled = old_channel.enabled;
            next_channel.color_srgb = old_channel.color_srgb;
            next_channel.opacity = old_channel.opacity;
            next_channel.inverted = old_channel.inverted;
            let window = previous_windows
                .get(&(old_layer.layer_id, old_channel.source_index))
                .copied()
                .unwrap_or([old_channel.window_start, old_channel.window_end]);
            next_channel.window_start = window[0];
            next_channel.window_end = window[1];
            next_windows.insert((next_layer.layer_id, next_channel.source_index), window);
        }
    }
    (next, next_windows)
}

fn set_analysis_descriptor_display(
    image: &DatasetImageDescriptor,
    automatic: bool,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    display_epoch: RwSignal<u64>,
) {
    let defaults = image.layers.clone();
    let (next_layers, next_windows) = if automatic || layers.get_untracked().is_empty() {
        let windows = analysis_default_windows(&defaults);
        (defaults, windows)
    } else {
        preserve_analysis_display(&layers.get_untracked(), &windows.get_untracked(), defaults)
    };
    layers.set(next_layers);
    windows.set(next_windows);
    display_epoch.update(|epoch| *epoch = epoch.wrapping_add(1));
}

#[cfg(test)]
mod analysis_display_tests {
    use super::*;

    fn channel(
        index: usize,
        label: Option<&str>,
        color: [u8; 3],
        window: [f64; 2],
    ) -> ChannelSummary {
        ChannelSummary {
            source_index: index,
            label: label.map(str::to_owned),
            enabled: true,
            color_srgb: color,
            window_start: window[0],
            window_end: window[1],
            opacity: 1.0,
            inverted: false,
        }
    }

    fn layer(channels: Vec<ChannelSummary>) -> LayerChannelSummary {
        LayerChannelSummary {
            layer_id: 0,
            name: "image".into(),
            visible: true,
            channels,
            storage: None,
        }
    }

    #[test]
    fn preserved_analysis_display_matches_names_and_leaves_new_channels_at_defaults() {
        let previous = vec![layer(vec![
            channel(0, Some("DAPI"), [0, 0, 255], [10.0, 100.0]),
            channel(1, Some("GFP"), [0, 255, 0], [20.0, 200.0]),
        ])];
        let previous_windows = HashMap::from([((0, 0), [12.0, 90.0]), ((0, 1), [25.0, 180.0])]);
        let next = vec![layer(vec![
            channel(0, Some("GFP"), [255, 255, 255], [0.0, 1.0]),
            channel(1, Some("DAPI"), [255, 255, 255], [0.0, 1.0]),
            channel(2, Some("new"), [255, 0, 0], [2.0, 8.0]),
        ])];
        let (merged, windows) = preserve_analysis_display(&previous, &previous_windows, next);
        assert_eq!(merged[0].channels[0].color_srgb, [0, 255, 0]);
        assert_eq!(windows[&(0, 0)], [25.0, 180.0]);
        assert_eq!(merged[0].channels[1].color_srgb, [0, 0, 255]);
        assert_eq!(windows[&(0, 1)], [12.0, 90.0]);
        assert_eq!(merged[0].channels[2].color_srgb, [255, 0, 0]);
        assert_eq!(windows[&(0, 2)], [2.0, 8.0]);
    }
}

#[component]
fn AnalysisChannelRow(
    layer_id: u64,
    channel: ChannelSummary,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
) -> impl IntoView {
    let index = channel.source_index;
    let name = channel
        .label
        .clone()
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| format!("Channel {}", index + 1));
    let state = RwSignal::new(channel.to_input());
    let initial_window = windows
        .get_untracked()
        .get(&(layer_id, index))
        .copied()
        .unwrap_or([channel.window_start, channel.window_end]);
    let window = RwSignal::new(initial_window);
    let bound = if channel.window_end <= 255.0 {
        255.0
    } else if channel.window_end <= 4_095.0 {
        4_095.0
    } else if channel.window_end <= 65_535.0 {
        65_535.0
    } else {
        channel.window_end.max(1.0)
    };
    let commit_state = move || {
        let next = state.get_untracked();
        layers.update(|all| {
            if let Some(channel) = all
                .iter_mut()
                .find(|layer| layer.layer_id == layer_id)
                .and_then(|layer| {
                    layer
                        .channels
                        .iter_mut()
                        .find(|channel| channel.source_index == index)
                })
            {
                channel.enabled = next.enabled;
                channel.color_srgb = next.color_srgb;
                channel.opacity = next.opacity;
                channel.inverted = next.inverted;
            }
        });
    };
    view! {
        <div class="analysis-channel-row">
            <div class="channel-header">
                <input type="checkbox" prop:checked=move || state.get().enabled
                    on:change=move |ev| { state.update(|value| value.enabled = event_target_checked(&ev)); commit_state(); }/>
                <span class="channel-name">{name.clone()}</span>
                <ChannelColorPicker label=name state=state commit=Callback::new(move |_| commit_state())/>
            </div>
            <Show when=move || state.get().enabled>
                <ContrastRange label="Contrast" window=window bound=bound commit=Callback::new(move |value| {
                    windows.update(|all| { all.insert((layer_id, index), value); });
                })/>
                <label class="slider-row"><span>"Opacity"</span><input type="range" min="0" max="100"
                    prop:value=move || (state.get().opacity * 100.0).round().to_string()
                    on:input=move |ev| {
                        if let Ok(value) = event_target_value(&ev).parse::<f32>() {
                            state.update(|current| current.opacity = value / 100.0);
                            commit_state();
                        }
                    }/><span class="slider-value">{move || format!("{:.0}%", state.get().opacity * 100.0)}</span></label>
            </Show>
        </div>
    }
}

#[component]
fn ImagePaneCore(
    pane_id: PaneId,
    descriptor: DatasetImageDescriptor,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    focus: RwSignal<[f64; 3]>,
    zoom: RwSignal<f64>,
    cut: RwSignal<u32>,
    timepoint: RwSignal<u32>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let descriptor = StoredValue::new(descriptor);
    let resource_key = StoredValue::new(DatasetResourceKey {
        dataset_id: descriptor.get_value().dataset_id.clone(),
        source_revision: descriptor.get_value().source_revision.clone(),
    });
    let node_ref = NodeRef::<leptos::html::Div>::new();
    let layout_tick = RwSignal::new(0_u32);
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(0).await;
        layout_tick.update(|tick| *tick = tick.wrapping_add(1));
    });
    let geometry = move || -> Option<(f64, f64, [f64; 2])> {
        let _ = layout_tick.get();
        let _ = session.layout_tick.get();
        let _ = session.analysis_split_ratio.get();
        let pane = node_ref.get()?;
        let rect = pane.get_bounding_client_rect();
        let descriptor = descriptor.get_value();
        let shape = descriptor.voxel_shape_xyz;
        let spacing = descriptor.voxel_spacing_xyz;
        let fit = (rect.width() / (f64::from(shape[0].max(1)) * spacing[0].max(f64::EPSILON)))
            .min(rect.height() / (f64::from(shape[1].max(1)) * spacing[1].max(f64::EPSILON)));
        (fit.is_finite() && fit > 0.0).then_some((
            rect.width(),
            rect.height(),
            [fit * spacing[0], fit * spacing[1]],
        ))
    };
    let visible_tiles = move || -> Option<SliceTileSet> {
        let descriptor = descriptor.get_value();
        let pane = node_ref.get()?;
        let [physical_width, physical_height] = {
            let (width, height) = physical_size(&pane);
            [width, height]
        };
        let (width, height, base_scale) = geometry()?;
        let level = plane_tile_level(
            Plane::Xy,
            descriptor.voxel_shape_xyz,
            &descriptor.pyramid_shapes_xyz,
            [physical_width, physical_height],
            zoom.get(),
            descriptor.voxel_spacing_xyz,
        );
        let level_shape = *descriptor.pyramid_shapes_xyz.get(level)?;
        let scale = base_scale.map(|value| value * zoom.get());
        let centre = focus.get();
        let bounds = [
            (centre[0] - width * 0.5 / scale[0]).max(0.0),
            (centre[1] - height * 0.5 / scale[1]).max(0.0),
            (centre[0] + width * 0.5 / scale[0]).min(f64::from(descriptor.voxel_shape_xyz[0])),
            (centre[1] + height * 0.5 / scale[1]).min(f64::from(descriptor.voxel_shape_xyz[1])),
        ];
        if bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
            return None;
        }
        let tile_edge = adaptive_plane_tile_edge([
            base_scale[0] * zoom.get() * f64::from(descriptor.voxel_shape_xyz[0])
                / f64::from(level_shape[0].max(1))
                * f64::from(physical_width)
                / width.max(1.0),
            base_scale[1] * zoom.get() * f64::from(descriptor.voxel_shape_xyz[1])
                / f64::from(level_shape[1].max(1))
                * f64::from(physical_height)
                / height.max(1.0),
        ]);
        let source_bounds = [
            (bounds[0] * f64::from(level_shape[0])
                / f64::from(descriptor.voxel_shape_xyz[0].max(1)))
            .floor() as u32,
            (bounds[1] * f64::from(level_shape[1])
                / f64::from(descriptor.voxel_shape_xyz[1].max(1)))
            .floor() as u32,
            (bounds[2] * f64::from(level_shape[0])
                / f64::from(descriptor.voxel_shape_xyz[0].max(1)))
            .ceil() as u32,
            (bounds[3] * f64::from(level_shape[1])
                / f64::from(descriptor.voxel_shape_xyz[1].max(1)))
            .ceil() as u32,
        ];
        let recipe = TileDisplayRecipe::from_layers(&layers.get(), &windows.get());
        let mut tiles = Vec::new();
        for tile_y in source_bounds[1] / tile_edge..=source_bounds[3].saturating_sub(1) / tile_edge
        {
            for tile_x in
                source_bounds[0] / tile_edge..=source_bounds[2].saturating_sub(1) / tile_edge
            {
                let source_x = tile_x * tile_edge;
                let source_y = tile_y * tile_edge;
                tiles.push(SliceTilePlacement {
                    src: plane_tile_url(
                        &session.origin.get(),
                        &descriptor.dataset_id,
                        Plane::Xy,
                        level as u32,
                        cut.get(),
                        tile_x,
                        tile_y,
                        tile_edge,
                        timepoint.get(),
                        &descriptor.source_revision,
                        &recipe,
                    ),
                    source_x,
                    source_y,
                    source_width: tile_edge.min(level_shape[0].saturating_sub(source_x)),
                    source_height: tile_edge.min(level_shape[1].saturating_sub(source_y)),
                });
            }
        }
        Some(SliceTileSet {
            content_key: TileContentKey {
                dataset: descriptor.dataset_id,
                source: format!("image:{}", descriptor.source_revision),
                plane: Plane::Xy,
                cut: cut.get(),
                timepoint: timepoint.get(),
                render_generation: 0,
            },
            level,
            tiles,
        })
    };
    let tile_transform = move |level: usize| -> String {
        let descriptor = descriptor.get_value();
        let Some(level_shape) = descriptor.pyramid_shapes_xyz.get(level) else {
            return String::new();
        };
        let Some((width, height, base_scale)) = geometry() else {
            return String::new();
        };
        let centre = focus.get();
        let scale = base_scale.map(|value| value * zoom.get());
        let x_scale =
            scale[0] * f64::from(descriptor.voxel_shape_xyz[0]) / f64::from(level_shape[0].max(1));
        let y_scale =
            scale[1] * f64::from(descriptor.voxel_shape_xyz[1]) / f64::from(level_shape[1].max(1));
        format!(
            "matrix({x_scale},0,0,{y_scale},{},{})",
            width * 0.5 - centre[0] * scale[0],
            height * 0.5 - centre[1] * scale[1]
        )
    };
    let active = RwSignal::new(None::<SliceTileSet>);
    let committed = RwSignal::new(None::<SliceTileSet>);
    let pending = RwSignal::new(HashSet::<String>::new());
    let epoch = RwSignal::new(0_u64);
    let progressive = RwSignal::new(false);
    Effect::new(move |_| {
        let desired = visible_tiles();
        if active.get_untracked() == desired {
            return;
        }
        progressive.set(
            committed
                .get_untracked()
                .zip(desired.clone())
                .is_some_and(|(old, next)| old.content_key == next.content_key),
        );
        epoch.update(|value| *value = value.wrapping_add(1));
        let key = resource_key.get_value();
        let missing = desired
            .as_ref()
            .map(|set| {
                set.tiles
                    .iter()
                    .map(|tile| tile.src.clone())
                    .filter(|url| {
                        !session
                            .image_resources
                            .with_value(|pool| pool.tile_loaded(&key, url))
                    })
                    .collect()
            })
            .unwrap_or_default();
        pending.set(missing);
        active.set(desired.clone());
        if pending.get_untracked().is_empty() {
            committed.set(desired);
        }
    });
    let drag = StoredValue::new(None::<(i32, i32, [f64; 3])>);
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        drag.set_value(Some((ev.client_x(), ev.client_y(), focus.get_untracked())));
        if let Some(target) = ev
            .current_target()
            .and_then(|value| value.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
        ev.prevent_default();
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some((x, y, start)) = drag.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            drag.set_value(None);
            return;
        }
        if let Some((_, _, base)) = geometry() {
            let scale = base.map(|value| value * zoom.get_untracked());
            focus.update(|value| {
                value[0] = start[0] - f64::from(ev.client_x() - x) / scale[0];
                value[1] = start[1] - f64::from(ev.client_y() - y) / scale[1];
            });
        }
        ev.prevent_default();
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        zoom.update(|value| *value = (*value * (-ev.delta_y() * 0.0015).exp()).max(0.05));
        ev.prevent_default();
    };
    let scale_bar = move || {
        let (_, _, base_scale) = geometry()?;
        let descriptor = descriptor.get_value();
        scale_bar_spec(
            base_scale[0] * zoom.get(),
            descriptor.voxel_spacing_xyz[0],
            descriptor.spatial_units_xyz[0].as_deref(),
        )
    };
    view! {
        <div class="image-pane-core" data-pane-id=pane_id.0 node_ref=node_ref
            on:pointerdown=on_down on:pointermove=on_move
            on:pointerup=move |_| drag.set_value(None) on:pointercancel=move |_| drag.set_value(None)
            on:dragstart=move |ev: web_sys::DragEvent| ev.prevent_default() on:wheel=on_wheel>
            <ProgressiveImageLayer resource_key=Callback::new(move |_| resource_key.get_value()) active=active committed=committed
                pending=pending epoch=epoch progressive=progressive
                tile_transform=Callback::new(move |level| tile_transform(level))/>
            <div class="image-pane-status">{move || {
                let left = pending.get().len();
                let plane = if descriptor.get_value().voxel_shape_xyz[2] > 1 {
                    format!("XY · Z {}", cut.get())
                } else {
                    "XY".to_owned()
                };
                if left == 0 { plane } else { format!("Loading {left} tile{} · {plane}", if left == 1 { "" } else { "s" }) }
            }}</div>
            <div class="scale-bar-row">
                {move || scale_bar().map(|(width, label)| view! {
                    <div class="scale-bar" style:width=format!("{width}px")><span>{label}</span></div>
                })}
            </div>
        </div>
    }
}

fn SourceObjectPane() -> impl IntoView {
    let session = expect_context::<Session>();
    let descriptor = RwSignal::new(None::<DatasetImageDescriptor>);
    let layers = RwSignal::new(Vec::<LayerChannelSummary>::new());
    let windows = RwSignal::new(HashMap::<(u64, usize), [f64; 2]>::new());
    let automatic_display = RwSignal::new(true);
    let display_epoch = RwSignal::new(0_u64);
    let focus = RwSignal::new([0.0; 3]);
    let zoom = RwSignal::new(1.0_f64);
    let cut = RwSignal::new(0_u32);
    let timepoint = RwSignal::new(0_u32);
    let pane_id = session.allocate_pane_id();
    let requested_dataset = StoredValue::new(None::<String>);
    let descriptor_error = RwSignal::new(None::<String>);
    let descriptor_retry = RwSignal::new(0_u32);
    let fitted_object = StoredValue::new(None::<ObjectRef>);

    let fit_selected = move || {
        let (Some(point), Some(image)) = (
            session.analysis_selected_object.get_untracked(),
            descriptor.get_untracked(),
        ) else {
            return;
        };
        let locator = point.locator;
        focus.set(locator.centroid_xyz);
        cut.set(
            locator.centroid_xyz[2]
                .round()
                .clamp(0.0, f64::from(image.voxel_shape_xyz[2].saturating_sub(1)))
                as u32,
        );
        timepoint.set(
            point
                .object
                .timepoint
                .unwrap_or(0)
                .min(image.timepoint_count.saturating_sub(1)),
        );
        let object_width = (locator.bounds_max_xyz[0] - locator.bounds_min_xyz[0]).max(1.0) * 1.5;
        let object_height = (locator.bounds_max_xyz[1] - locator.bounds_min_xyz[1]).max(1.0) * 1.5;
        zoom.set(
            (f64::from(image.voxel_shape_xyz[0]) / object_width)
                .min(f64::from(image.voxel_shape_xyz[1]) / object_height)
                .max(0.05),
        );
        fitted_object.set_value(Some(point.object));
    };

    Effect::new(move |_| {
        let _ = descriptor_retry.get();
        let Some(point) = session.analysis_selected_object.get() else {
            descriptor.set(None);
            descriptor_error.set(None);
            requested_dataset.set_value(None);
            return;
        };
        let dataset = point.object.dataset_id.0.clone();
        if requested_dataset.get_value().as_ref() != Some(&dataset) {
            requested_dataset.set_value(Some(dataset.clone()));
            descriptor.set(None);
            descriptor_error.set(None);
            if let Some(cached) = session.cached_image_descriptor(&dataset) {
                set_analysis_descriptor_display(
                    &cached,
                    automatic_display.get_untracked(),
                    layers,
                    windows,
                    display_epoch,
                );
                descriptor.set(Some(cached));
            } else {
                let url = dataset_image_url(&session.origin.get_untracked(), &dataset);
                spawn_local(async move {
                    match get_json::<DatasetImageDescriptor>(&url).await {
                        Ok(image) if requested_dataset.get_value().as_ref() == Some(&dataset) => {
                            session.cache_image_descriptor(image.clone());
                            set_analysis_descriptor_display(
                                &image,
                                automatic_display.get_untracked(),
                                layers,
                                windows,
                                display_epoch,
                            );
                            descriptor.set(Some(image));
                        }
                        Ok(_) => {}
                        Err(message)
                            if requested_dataset.get_value().as_ref() == Some(&dataset) =>
                        {
                            descriptor_error.set(Some(message.clone()));
                            session.fail(message);
                        }
                        Err(_) => {}
                    }
                });
            }
        }
        if descriptor.get().is_some() && fitted_object.get_value().as_ref() != Some(&point.object) {
            fit_selected();
        }
    });

    view! {
        <Show when=move || session.analysis_selected_object.get().is_some() fallback=|| view! {
            <p>"Select a point in the embedding to inspect its source object."</p>
        }>
            {move || {
                let point = session.analysis_selected_object.get()?;
                let collection = session.selected_collection.get()?;
                let collection_id = collection.id.0.clone();
                let collection_created_at_ms = collection.provenance.created_at_ms;
                let dataset = point.object.dataset_id.0.clone();
                let open_dataset = dataset.clone();
                let gallery_collection_id = StoredValue::new(collection_id);
                let image_metadata = collection.sources.iter()
                    .find(|source| source.dataset_id == point.object.dataset_id)
                    .map(|source| source.image_metadata.iter().map(|(key, value)| {
                        let label = value.display_name().unwrap_or(key).to_owned();
                        let mut text = metadata_property_text(value);
                        if let Some(unit) = value.unit() { text.push(' '); text.push_str(unit); }
                        (label, text)
                    }).collect::<Vec<_>>())
                    .unwrap_or_default();
                let has_image_metadata = !image_metadata.is_empty();
                let image_metadata = StoredValue::new(image_metadata);
                Some(view! {
                    <div class="source-object-heading">
                        <span><strong>{dataset}</strong>{format!(" · object {}", point.object.object_id)}</span>
                        <button class="plain-button" disabled=move || descriptor.get().is_none() on:click=move |_| {
                            if let Some(image) = descriptor.get_untracked() {
                                session.open_from_image_view(PendingImageView {
                                    dataset: open_dataset.clone(), focus: focus.get_untracked(), zoom: zoom.get_untracked(),
                                    cut: cut.get_untracked(), timepoint: timepoint.get_untracked(),
                                    layers: layers.get_untracked(), windows: windows.get_untracked(),
                                });
                                session.cache_image_descriptor(image);
                            }
                        }>"Open dataset"</button>
                    </div>
                    <div class="source-image-toolbar">
                        <button class="plain-button" on:click=move |_| fit_selected()>"Fit object"</button>
                        <button class="plain-button" class:active=move || automatic_display.get()
                            aria-pressed=move || automatic_display.get().to_string()
                            title="Use each source image's own channel colors and contrast"
                            on:click=move |_| {
                                let enabled = !automatic_display.get_untracked();
                                automatic_display.set(enabled);
                                if enabled {
                                    if let Some(image) = descriptor.get_untracked() {
                                        set_analysis_descriptor_display(
                                            &image, true, layers, windows, display_epoch,
                                        );
                                    }
                                }
                            }>"Auto color"</button>
                        <Show when=move || descriptor.get().is_some_and(|image| image.voxel_shape_xyz[2] > 1)>
                            <button class="plain-button" on:click=move |_| cut.update(|value| *value = value.saturating_sub(1))>"− Z"</button>
                            <input type="range" aria-label="Z plane" min="0" max=move || descriptor.get().map(|image| image.voxel_shape_xyz[2].saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || cut.get().to_string() on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { cut.set(value); }/>
                            <button class="plain-button" on:click=move |_| if let Some(image) = descriptor.get_untracked() {
                                cut.update(|value| *value = value.saturating_add(1).min(image.voxel_shape_xyz[2].saturating_sub(1)));
                            }>"Z +"</button>
                            <span>{move || format!("Z {}", cut.get())}</span>
                        </Show>
                        <Show when=move || descriptor.get().is_some_and(|image| image.timepoint_count > 1)>
                            <span>"T"</span>
                            <input type="range" aria-label="Timepoint" min="0"
                                max=move || descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0).to_string()
                                prop:value=move || timepoint.get().to_string()
                                on:input=move |ev| {
                                    let parsed: Result<u32, _> = event_target_value(&ev).parse();
                                    if let (Ok(value), Some(image)) = (parsed, descriptor.get_untracked()) {
                                        timepoint.set(value.min(image.timepoint_count.saturating_sub(1)));
                                    }
                                }/>
                            <span>{move || format!("{} / {}", timepoint.get(), descriptor.get().map(|image| image.timepoint_count.saturating_sub(1)).unwrap_or(0))}</span>
                        </Show>
                        <span>{move || format!("{:.2}×", zoom.get())}</span>
                    </div>
                    <Show when=move || descriptor.get().is_some() fallback=move || view! {
                        <div class="analysis-loading">
                            {move || if let Some(message) = descriptor_error.get() {
                                view! {
                                    <div class="source-image-error" role="alert">
                                        <span>{message}</span>
                                        <button class="plain-button" on:click=move |_| {
                                            requested_dataset.set_value(None);
                                            descriptor_error.set(None);
                                            descriptor_retry.update(|value| *value = value.wrapping_add(1));
                                        }>"Retry"</button>
                                    </div>
                                }.into_any()
                            } else {
                                view! { <><span class="busy">"●"</span>" Loading source image…"</> }.into_any()
                            }}
                        </div>
                    }>
                        {move || descriptor.get().map(|image| view! {
                            <ImagePaneCore pane_id=pane_id descriptor=image layers=layers windows=windows focus=focus zoom=zoom cut=cut timepoint=timepoint/>
                        })}
                    </Show>
                    <details class="analysis-channels">
                        <summary>{move || format!("Channels ({})", layers.get().iter().map(|layer| layer.channels.len()).sum::<usize>())}</summary>
                        <For each=move || { layers.get().into_iter().flat_map(|layer| {
                            let epoch = display_epoch.get();
                            let id = layer.layer_id;
                            layer.channels.into_iter().map(move |channel| (epoch, id, channel))
                        }).collect::<Vec<_>>() } key=|(epoch, layer, channel)| (*epoch, *layer, channel.source_index)
                            children=move |(_, layer, channel)| view! { <AnalysisChannelRow layer_id=layer channel=channel layers=layers windows=windows/> }/>
                    </details>
                    <dl class="source-object-details">
                        <dt>"Table"</dt><dd>{point.object.table_id.0}</dd>
                        <dt>"Identity"</dt><dd>{point.object.identity_domain.0}</dd>
                        <dt>"Centre"</dt><dd>{format!("{:.1}, {:.1}, {:.1}", point.locator.centroid_xyz[0], point.locator.centroid_xyz[1], point.locator.centroid_xyz[2])}</dd>
                    </dl>
                    <Show when=move || has_image_metadata>
                        <dl class="source-object-details source-image-metadata">
                            <For each=move || image_metadata.get_value() key=|(label, _)| label.clone()
                                children=|(label, value)| view! { <dt>{label}</dt><dd>{value}</dd> }/>
                        </dl>
                    </Show>
                    {move || session.analysis_located_object.get().and_then(|located| located.stale.then(|| view! {
                        <div class="warning">"Source measurements changed after this collection was built. Rebuild this source partition before bulk operations."</div>
                    }))}
                    <Show when=move || { session.analysis_selected_objects.get().len() > 1 }>
                        <div class="analysis-crop-gallery">
                            <strong>{move || format!("{} selected", session.analysis_selected_objects.get().len())}</strong>
                            <div><For each=move || { session.analysis_selected_objects.get().into_iter().take(24).collect::<Vec<_>>() } key=|point| point.object.clone() children=move |point| {
                                let object = point.object.clone();
                                let label = format!("{} · {}", object.dataset_id.0, object.object_id);
                                let url = collection_object_crop_url(&session.origin.get_untracked(), &gallery_collection_id.get_value(), collection_created_at_ms, &object, &point.source_revision, 256, [0.0, 1.0], false);
                                view! { <button title=label on:click=move |_| session.select_analysis_point(point.clone(), false)><img src=url alt="Selected object crop"/></button> }
                            }/></div>
                        </div>
                    </Show>
                })
            }}
        </Show>
    }
}

/// The opened dataset's first view was refused for its storage (or its storage rules out every
/// view): the loading overlay then shows why and how to fix it instead of waiting.
fn dataset_refused(session: Session) -> bool {
    session
        .error
        .get()
        .is_some_and(|error| is_unrenderable_message(&error))
        || session.layers.get().iter().any(|layer| {
            layer
                .storage
                .as_ref()
                .is_some_and(|storage| storage.two_d_error.is_some())
        })
}

fn auth_blocked(session: Session) -> bool {
    session.auth_checked.get()
        && session
            .auth_session
            .get()
            .is_some_and(|auth| auth.required && !auth.authenticated)
}

#[component]
fn LoginPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let submit = move || session.login(username.get_untracked(), password.get_untracked());
    view! {
        <div class="login-page">
            <form class="login-card" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                <h1>"ROZT"</h1>
                <div class="subtitle">"Sign in to this server"</div>
                <Show when=move || session.auth_session.get().is_some_and(|auth| auth.no_accounts)>
                    <div class="login-warning" role="alert">
                        <strong>"No accounts exist on this server yet."</strong>
                        " Nobody can sign in until an administrator adds one on the server with "
                        <code>"newvolim-server users add <name>"</code>
                        ", or offers guest access with "
                        <code>"newvolim-server users guest enable"</code>"."
                    </div>
                </Show>
                <label>"User"<input autocomplete="username" prop:value=move || username.get() on:input=move |ev| username.set(event_target_value(&ev))/></label>
                <label>"Password"<input type="password" autocomplete="current-password" prop:value=move || password.get() on:input=move |ev| password.set(event_target_value(&ev))/></label>
                <button type="submit" class="accent-button">"Sign in"</button>
                <Show when=move || session.auth_session.get().is_some_and(|auth| auth.guest_available)>
                    <div class="login-or">"or"</div>
                    <button type="button" class="plain-button guest-button" title="No password needed. The guest account may be read-only."
                        on:click=move |_| session.login_guest()>"Continue as guest"</button>
                </Show>
                <Show when=move || session.error.get().is_some()><div class="error">{move || session.error.get().unwrap_or_default()}</div></Show>
            </form>
        </div>
    }
}

#[component]
fn FrontPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(HashSet::<String>::new());
    view! {
        <div class="front-page">
            <div class="front-browser">
                <h1>"ROZT"</h1>
                <div class="browser-list">
                    {move || {
                        let entries = session.dataset_entries.get();
                        if entries.is_empty() {
                            view! { <div class="hint">"No datasets listed. Configure the server with --dataset name=path, or point this page at another server below."</div> }.into_any()
                        } else {
                            let plates = session.plates.get();
                            dataset_browser_rows(entries, &expanded.get(), &plates).into_iter().map(|row| match row {
                                DatasetBrowserRow::Folder { name, key, depth, open, plate, descendant_plate_count } => {
                                    let plate_id = StoredValue::new(plate.as_ref().map(|plate| plate.id.clone()));
                                    let action = plate.as_ref().map(|_| "Open plate".to_owned()).or_else(||
                                        (descendant_plate_count > 0).then(|| format!("{descendant_plate_count} plate{}", if descendant_plate_count == 1 { "" } else { "s" })));
                                    let has_action = action.is_some();
                                    let action_label = StoredValue::new(action.unwrap_or_default());
                                    view! {
                                    <div class="browser-folder" style=format!("--tree-indent:{}px", depth * 14)>
                                        <button class="browser-folder-main" on:click=move |_| expanded.update(|folders| { if !folders.remove(&key) { folders.insert(key.clone()); } })>
                                            <span class="icon">{if open { "▾" } else { "▸" }}</span>
                                            <span class="name">{name}</span>
                                        </button>
                                        <Show when=move || has_action>
                                            <button class="plate-folder-action" on:click=move |_| {
                                                if let Some(id) = plate_id.get_value() { session.open_plate(id); } else { session.show_plates(); }
                                            }>{move || action_label.get_value()}</button>
                                        </Show>
                                    </div>
                                    }.into_any()
                                },
                                DatasetBrowserRow::Dataset { entry, depth } => {
                                    let open_name = entry.name.clone();
                                    let metadata_name = entry.name.clone();
                                    let metadata_open = RwSignal::new(false);
                                    let label = entry.path.last().cloned().unwrap_or_else(|| entry.name.clone());
                                    let kind = if entry.overlay_of.is_some() {
                                        "overlay".to_owned()
                                    } else if !entry.overlays.is_empty() {
                                        format!("OME-Zarr · {} overlay{}", entry.overlays.len(), if entry.overlays.len() == 1 { "" } else { "s" })
                                    } else {
                                        "OME-Zarr".to_owned()
                                    };
                                    let title = match &entry.overlay_of {
                                        Some(image) => format!("{} — labels and tables over {image}", entry.path.join("/")),
                                        None => entry.path.join("/"),
                                    };
                                    view! {
                                        <div class="browser-dataset-row">
                                            <button class="browser-row" style=format!("--tree-indent:{}px", depth * 14) title=title on:click=move |_| session.open(open_name.clone())>
                                                <span class="icon">{if entry.overlay_of.is_some() { "◫" } else { "▣" }}</span>
                                                <span class="name">{label}</span>
                                                <span class="kind">{kind}</span>
                                            </button>
                                            <button class="browser-row-menu" title="Edit image metadata" aria-label="Edit image metadata" on:click=move |_| metadata_open.set(true)>"…"</button>
                                            <ImageMetadataEditor dataset=metadata_name open=metadata_open/>
                                        </div>
                                    }.into_any()
                                }
                            }).collect_view().into_any()
                        }
                    }}
                </div>
                <div class="connect">
                    <button class="accent-button" on:click=move |_| session.connect()>"Connect"</button>
                    <input
                        type="url"
                        placeholder="server URL (empty = this page's origin)"
                        prop:value=move || session.origin_entry.get()
                        on:input=move |ev| session.origin_entry.set(event_target_value(&ev))
                        on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Enter" { session.connect() }
                    />
                    <button class="plain-button" title="Scan configured directories again" on:click=move |_| session.rescan_datasets()>"Rescan"</button>
                </div>
                <div class="hint">{move || session.status.get()}</div>
                <Show when=move || session.error.get().is_some()>
                    <div class="error">{move || session.error.get().unwrap_or_default()}</div>
                </Show>
            </div>
        </div>
    }
}

fn plate_well_metric(well: &PlateWell, mode: PlateDisplayMode) -> Option<u64> {
    let values = well
        .fields
        .iter()
        .flat_map(|field| &field.tracking)
        .filter_map(|result| match mode {
            PlateDisplayMode::Detections => result.detections,
            PlateDisplayMode::Tracks => result.tracks,
            _ => None,
        });
    let mut seen = false;
    let total = values.fold(0_u64, |total, value| {
        seen = true;
        total.saturating_add(value)
    });
    seen.then_some(total)
}

fn plate_well_key(row: &str, column: &str) -> String {
    format!("{row}\u{1f}{column}")
}

fn format_plate_statistic(value: f64) -> String {
    if value.abs() >= 10_000.0 || (value != 0.0 && value.abs() < 0.01) {
        format!("{value:.2e}")
    } else {
        format!("{value:.2}")
    }
}

#[component]
fn PlateThumbnail(dataset: String, size: u32) -> impl IntoView {
    let session = expect_context::<Session>();
    let loaded = RwSignal::new(false);
    let failed = RwSignal::new(false);
    let source = dataset_thumbnail_url(&session.origin.get_untracked(), &dataset, size);
    view! {
        <span class="plate-thumbnail">
            <Show when=move || !loaded.get() && !failed.get()>
                <span class="plate-thumbnail-status"><span class="busy">"●"</span>" Loading…"</span>
            </Show>
            <Show when=move || failed.get()>
                <span class="plate-missing">"No preview"</span>
            </Show>
            <img
                loading="lazy"
                alt=""
                src=source
                class:pending=move || !loaded.get()
                on:load=move |_| loaded.set(true)
                on:error=move |_| failed.set(true)
            />
        </span>
    }
}

#[component]
fn PlatesPage() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="plates-page">
            <Show when=move || session.selected_plate.get().is_some() fallback=move || view! {
                <div class="plate-catalog-header">
                    <div><h1>"Plates"</h1><p>"Open a plate to inspect its layout. Image data is loaded only when miniature view is selected."</p></div>
                    <button class="plain-button" on:click=move |_| session.show_plates()>"Refresh list"</button>
                </div>
                <Show when=move || session.plates.get().is_empty()>
                    <div class="plates-empty">"No OME-Zarr plates were found under the configured roots."</div>
                </Show>
                <div class="plate-catalog">
                    <For each=move || session.plates.get() key=|plate| plate.id.clone() children=move |plate| {
                        let id = plate.id.clone();
                        let fields = plate.maximum_field_count.map(|count| format!(" · up to {count} fields/well")).unwrap_or_default();
                        view! {
                            <button class="plate-card" on:click=move |_| session.open_plate(id.clone())>
                                <strong>{plate.name}</strong>
                                <span>{plate.path.join("/")}</span>
                                <span>{format!("{} × {} · {} populated wells{} · {} acquisition{}",
                                    plate.row_count, plate.column_count, plate.well_count, fields,
                                    plate.acquisition_count, if plate.acquisition_count == 1 { "" } else { "s" })}</span>
                            </button>
                        }
                    }/>
                </div>
            }>
                {move || session.selected_plate.get().map(|plate| view! { <PlateWorkspace plate=plate/> })}
            </Show>
            <Show when=move || session.plate_loading.get()><div class="plate-loading"><span class="busy">"●"</span>" Loading plate metadata…"</div></Show>
            <Show when=move || session.plate_error.get().is_some()><div class="error">{move || session.plate_error.get().unwrap_or_default()}</div></Show>
        </div>
    }
}

#[component]
fn PlateWorkspace(plate: PlateDetail) -> impl IntoView {
    let session = expect_context::<Session>();
    let plate_for_grid = plate.clone();
    let plate_for_inspector = plate.clone();
    let statistic_columns = RwSignal::new(Vec::<String>::new());
    let statistic_column = RwSignal::new(String::new());
    let statistic_ranges = RwSignal::new(HashMap::<String, [f64; 2]>::new());
    let statistic_plots = RwSignal::new(HashMap::<String, GatePlotResponse>::new());
    let statistic_selected_wells = RwSignal::new(Vec::<String>::new());
    let statistic_loading = RwSignal::new(false);
    let statistic_catalog_loading = RwSignal::new(false);
    let statistic_error = RwSignal::new(None::<String>);
    let statistic_generation = StoredValue::new(0_u64);
    let statistic_sources = Rc::new(
        plate
            .wells
            .iter()
            .flat_map(|well| {
                well.fields.iter().flat_map(|field| {
                    field.tracking.iter().map(|tracking| {
                        (
                            plate_well_key(&well.row, &well.column),
                            tracking.dataset.clone(),
                            tracking.objects.clone(),
                        )
                    })
                })
            })
            .collect::<Vec<_>>(),
    );
    let statistic_well_count = statistic_sources
        .iter()
        .map(|(well, _, _)| well)
        .collect::<HashSet<_>>()
        .len();
    let catalog_sources = Rc::clone(&statistic_sources);
    Effect::new(move |_| {
        if session.plate_display.get() != PlateDisplayMode::Statistics
            || !statistic_columns.get().is_empty()
            || statistic_catalog_loading.get()
        {
            return;
        }
        if catalog_sources.is_empty() {
            statistic_error.set(Some("This plate has no object measurements.".into()));
            return;
        }
        statistic_catalog_loading.set(true);
        statistic_error.set(None);
        let origin = session.origin.get_untracked();
        let sources = Rc::clone(&catalog_sources);
        spawn_local(async move {
            let mut common: Option<HashMap<String, [f64; 2]>> = None;
            let mut failures = 0usize;
            for (_, dataset, objects) in sources.iter() {
                let url = features_url(&origin, dataset);
                let Ok(manifest) = get_json::<FeatureManifest>(&url).await else {
                    failures += 1;
                    continue;
                };
                let current = manifest
                    .objects
                    .into_iter()
                    .find(|summary| summary.name == *objects)
                    .map(|summary| {
                        summary
                            .columns
                            .into_iter()
                            .filter_map(|column| {
                                column.numeric.then_some((column.name, column.range?))
                            })
                            .collect::<HashMap<_, _>>()
                    })
                    .unwrap_or_default();
                if let Some(common) = &mut common {
                    common.retain(|name, range| {
                        let Some(next) = current.get(name) else {
                            return false;
                        };
                        range[0] = range[0].min(next[0]);
                        range[1] = range[1].max(next[1]);
                        true
                    });
                } else {
                    common = Some(current);
                }
            }
            let ranges = common.unwrap_or_default();
            let mut columns = ranges.keys().cloned().collect::<Vec<_>>();
            columns.sort();
            let preferred = columns
                .iter()
                .find(|name| {
                    let name = name.to_ascii_lowercase();
                    (name.contains("fluor") || name.contains("intensity") || name.contains("mean"))
                        && !matches!(name.as_str(), "x" | "y" | "z")
                })
                .cloned()
                .or_else(|| columns.first().cloned());
            statistic_ranges.set(ranges);
            statistic_columns.set(columns);
            if let Some(column) = preferred {
                statistic_column.set(column);
            } else {
                statistic_error.set(Some("The wells have no numeric property in common.".into()));
            }
            if failures > 0 {
                statistic_error.set(Some(format!(
                    "Could not read measurements from {failures} wells."
                )));
            }
            statistic_catalog_loading.set(false);
        });
    });
    let plot_sources = Rc::clone(&statistic_sources);
    Effect::new(move |_| {
        if session.plate_display.get() != PlateDisplayMode::Statistics {
            return;
        }
        let column = statistic_column.get();
        if column.is_empty() {
            return;
        }
        let x_range = statistic_ranges.get().get(&column).copied();
        let generation = statistic_generation.get_value().wrapping_add(1);
        statistic_generation.set_value(generation);
        statistic_plots.set(HashMap::new());
        statistic_loading.set(true);
        statistic_error.set(None);
        let origin = session.origin.get_untracked();
        let sources = Rc::clone(&plot_sources);
        spawn_local(async move {
            let mut failures = 0usize;
            for (well, dataset, objects) in sources.iter() {
                let request = GatePlotRequest {
                    kind: GatePlotKind::Histogram,
                    x: column.clone(),
                    y: None,
                    color: None,
                    x_range,
                    bins: 48,
                    gate: GateDefinition::default(),
                };
                let url = object_gate_plot_url(&origin, dataset, objects);
                match post_json::<GatePlotResponse, _>(&url, &request).await {
                    Ok(plot) if statistic_generation.get_value() == generation => {
                        statistic_plots.update(|plots| {
                            plots.insert(well.clone(), plot);
                        });
                    }
                    Ok(_) => return,
                    Err(_) => failures += 1,
                }
            }
            if statistic_generation.get_value() == generation {
                statistic_loading.set(false);
                if failures > 0 {
                    statistic_error.set(Some(format!(
                        "{failures} well{} did not contain this property.",
                        if failures == 1 { "" } else { "s" }
                    )));
                }
            }
        });
    });
    view! {
        <div class="plate-workspace">
            <header class="plate-workspace-header">
                <button class="plain-button" on:click=move |_| {
                    session.selected_plate.set(None);
                    session.selected_plate_well.set(None);
                    update_workspace_url(WorkspacePage::Plates, None, None);
                }>"← All plates"</button>
                <div class="plate-heading"><h1>{plate.name.clone()}</h1><span>{plate.path.join("/")}</span></div>
                <label>"Display"
                    <select on:change=move |ev| session.plate_display.set(match event_target_value(&ev).as_str() {
                        "none" => PlateDisplayMode::None,
                        "layout" => PlateDisplayMode::Layout,
                        "miniatures" => PlateDisplayMode::Miniatures,
                        "detections" => PlateDisplayMode::Detections,
                        "tracks" => PlateDisplayMode::Tracks,
                        "statistics" => PlateDisplayMode::Statistics,
                        "qc" => PlateDisplayMode::Qc,
                        _ => PlateDisplayMode::None,
                    })>
                        <option value="none" selected=move || session.plate_display.get() == PlateDisplayMode::None>"None"</option>
                        <option value="layout" selected=move || session.plate_display.get() == PlateDisplayMode::Layout>"Field count"</option>
                        <option value="miniatures" selected=move || session.plate_display.get() == PlateDisplayMode::Miniatures>"Miniature images"</option>
                        <option value="detections" selected=move || session.plate_display.get() == PlateDisplayMode::Detections>"Detections"</option>
                        <option value="tracks" selected=move || session.plate_display.get() == PlateDisplayMode::Tracks>"Tracks"</option>
                        <option value="statistics" selected=move || session.plate_display.get() == PlateDisplayMode::Statistics>"Measured property"</option>
                        <option value="qc" selected=move || session.plate_display.get() == PlateDisplayMode::Qc>"QC"</option>
                    </select>
                </label>
                <Show when=move || session.plate_display.get() == PlateDisplayMode::Statistics>
                    <label>"Property"
                        <select disabled=move || statistic_columns.get().is_empty() on:change=move |ev| statistic_column.set(event_target_value(&ev))>
                            {move || statistic_columns.get().into_iter().map(|column| {
                                let selected_column = column.clone();
                                let label = column.clone();
                                view! { <option value=column prop:selected=move || statistic_column.get() == selected_column>{label}</option> }
                            }).collect_view()}
                        </select>
                    </label>
                    <span class="plate-statistic-average">{move || {
                        let means = statistic_plots.get().into_values().filter_map(|plot| plot.mean).collect::<Vec<_>>();
                        if means.is_empty() {
                            if statistic_loading.get() || statistic_catalog_loading.get() { "Plate average: loading…".into() } else { "Plate average: —".into() }
                        } else {
                            let average = means.iter().sum::<f64>() / means.len() as f64;
                            format!("Plate average {} · {}/{} wells", format_plate_statistic(average), means.len(), statistic_well_count)
                        }
                    }}</span>
                </Show>
            </header>
            <div class="plate-display-hint">{move || format!("{} Arrow keys move between populated wells.", match session.plate_display.get() {
                PlateDisplayMode::None => "Select a display when you want images or values inside the wells.",
                PlateDisplayMode::Layout => "Each populated well shows its number of image fields (sites).",
                PlateDisplayMode::Miniatures => "Each populated well shows a miniature of its representative field.",
                PlateDisplayMode::Detections => "Colour and number show the total detections across the well's tracking results.",
                PlateDisplayMode::Tracks => "Colour and number show the total tracks across the well's tracking results.",
                PlateDisplayMode::Statistics => "Colour and number show the mean property value; Shift-click wells to compare histograms.",
                PlateDisplayMode::Qc => "A check means every declared field maps to a dataset; warnings show mapped/declared fields.",
            })}</div>
            <div class="plate-workspace-body">
                <div class="plate-grid-scroll">
                    {move || {
                        let plate = plate_for_grid.clone();
                        let mode = session.plate_display.get();
                        let statistics = statistic_plots.get();
                        let statistic_range = statistics.values().filter_map(|plot| plot.mean).fold(None::<[f64; 2]>, |range, value| Some(match range { Some([lo, hi]) => [lo.min(value), hi.max(value)], None => [value, value] }));
                        let maximum = plate.wells.iter().filter_map(|well| plate_well_metric(well, mode)).max().unwrap_or(1).max(1);
                        let header = view! { <tr><th class="plate-corner"></th>{plate.columns.iter().map(|column| view! { <th>{column.clone()}</th> }).collect_view()}</tr> };
                        let rows = plate.rows.iter().map(|row| {
                            let cells = plate.columns.iter().map(|column| {
                                let well = plate.wells.iter().find(|well| &well.row == row && &well.column == column).cloned();
                                let Some(well) = well else { return view! { <td class="plate-empty"></td> }.into_any(); };
                                let select_row = well.row.clone();
                                let select_column = well.column.clone();
                                let selected_row = well.row.clone();
                                let selected_column = well.column.clone();
                                let selection_key = plate_well_key(&well.row, &well.column);
                                let selected_key = selection_key.clone();
                                let click_key = selection_key.clone();
                                let metric = plate_well_metric(&well, mode);
                                let statistic = statistics.get(&plate_well_key(&well.row, &well.column)).and_then(|plot| plot.mean);
                                let metric_style = if mode == PlateDisplayMode::Statistics {
                                    statistic.zip(statistic_range).map(|(value, [lo, hi])| {
                                        let fraction = if hi > lo { (value - lo) / (hi - lo) } else { 1.0 };
                                        format!("background:rgba(233,69,96,{:.3})", 0.12 + 0.76 * fraction)
                                    }).unwrap_or_default()
                                } else {
                                    metric.map(|value| format!("background:rgba(233,69,96,{:.3})", 0.12 + 0.76 * value as f64 / maximum as f64)).unwrap_or_default()
                                };
                                let representative = well.fields.iter().find_map(|field| field.dataset.clone());
                                let title = format!("{}{} · {} field{}", well.row, well.column, well.fields.len(), if well.fields.len() == 1 { "" } else { "s" });
                                view! {
                                    <td class="plate-well" class:selected=move || {
                                        if session.plate_display.get() == PlateDisplayMode::Statistics && !statistic_selected_wells.get().is_empty() {
                                            statistic_selected_wells.get().contains(&selected_key)
                                        } else {
                                            session.selected_plate_well.get().as_ref() == Some(&(selected_row.clone(), selected_column.clone()))
                                        }
                                    } style=metric_style>
                                        <button title=title on:click=move |event: web_sys::MouseEvent| {
                                            session.selected_plate_well.set(Some((select_row.clone(), select_column.clone())));
                                            if session.plate_display.get_untracked() == PlateDisplayMode::Statistics {
                                                statistic_selected_wells.update(|selected| {
                                                    if event.shift_key() {
                                                        if let Some(index) = selected.iter().position(|well| well == &click_key) { selected.remove(index); }
                                                        else { selected.push(click_key.clone()); }
                                                    } else {
                                                        selected.clear();
                                                        selected.push(click_key.clone());
                                                    }
                                                });
                                            } else {
                                                statistic_selected_wells.set(Vec::new());
                                            }
                                        }>
                                            {match mode {
                                                PlateDisplayMode::None => view! { <span></span> }.into_any(),
                                                PlateDisplayMode::Miniatures => representative.map(|dataset| view! {
                                                    <PlateThumbnail dataset=dataset size=144/>
                                                }.into_any()).unwrap_or_else(|| view! { <span class="plate-missing">"No image"</span> }.into_any()),
                                                PlateDisplayMode::Detections | PlateDisplayMode::Tracks => view! { <span class="plate-metric">{metric.map(|value| value.to_string()).unwrap_or_else(|| "—".into())}</span> }.into_any(),
                                                PlateDisplayMode::Statistics => view! { <span class="plate-metric">{statistic.map(format_plate_statistic).unwrap_or_else(|| if statistic_loading.get() { "Loading…".into() } else { "—".into() })}</span> }.into_any(),
                                                PlateDisplayMode::Qc => {
                                                    let mapped = well.fields.iter().filter(|field| field.dataset.is_some()).count();
                                                    if mapped == well.fields.len() && mapped > 0 { view! { <span class="plate-ok">"✓"</span> }.into_any() }
                                                    else { view! { <span class="plate-warning">{format!("! {mapped}/{}", well.fields.len())}</span> }.into_any() }
                                                },
                                                PlateDisplayMode::Layout => view! { <span class="plate-field-count">{format!("{} field{}", well.fields.len(), if well.fields.len() == 1 { "" } else { "s" })}</span> }.into_any(),
                                            }}
                                        </button>
                                    </td>
                                }.into_any()
                            }).collect_view();
                            view! { <tr><th>{row.clone()}</th>{cells}</tr> }
                        }).collect_view();
                        view! { <table class:miniatures=mode == PlateDisplayMode::Miniatures class:metric=matches!(mode, PlateDisplayMode::Detections | PlateDisplayMode::Tracks) class="plate-grid">{header}{rows}</table> }
                    }}
                </div>
                <PlateWellInspector plate=plate_for_inspector statistics=statistic_plots statistic_column=statistic_column statistic_loading=statistic_loading statistic_catalog_loading=statistic_catalog_loading statistic_error=statistic_error statistic_selected_wells=statistic_selected_wells/>
            </div>
        </div>
    }
}

#[component]
fn PlateStatisticHistogram(
    column: String,
    series: Vec<(String, GatePlotResponse)>,
    loading: bool,
    error: Option<String>,
) -> impl IntoView {
    let missing = series.is_empty();
    let chart = (!series.is_empty()).then(|| {
        let maximum = series
            .iter()
            .flat_map(|(_, response)| response.histogram.iter().map(|bin| bin.count))
            .max()
            .unwrap_or(1)
            .max(1) as f64;
        let range = series[0].1.x_range;
        let colors = ["#e94560", "#38bdf8", "#f6c85f", "#65d58a", "#c084fc", "#fb923c"];
        let lines = series
            .iter()
            .enumerate()
            .map(|(series_index, (_, response))| {
                let count = response.histogram.len().max(1) as f64;
                let points = response.histogram.iter().enumerate().map(|(index, bin)| {
                    let x = (index as f64 + 0.5) * 300.0 / count;
                    let y = 96.0 - 92.0 * bin.count as f64 / maximum;
                    format!("{x:.2},{y:.2}")
                }).collect::<Vec<_>>().join(" ");
                let style = format!("stroke:{}", colors[series_index % colors.len()]);
                view! { <polyline points=points style=style/> }
            })
            .collect_view();
        let legend = series.iter().enumerate().map(|(index, (well, response))| {
            let color = colors[index % colors.len()];
            let mean = response.mean.map(format_plate_statistic).unwrap_or_else(|| "—".into());
            view! { <span><i style=format!("background:{color}")></i>{format!("{well}: mean {mean}")}</span> }
        }).collect_view();
        view! {
            <div class="plate-statistic-chart">
                <div><strong>{column}</strong><span>{format!("{} well{} · shared range", series.len(), if series.len() == 1 { "" } else { "s" })}</span></div>
                <svg viewBox="0 0 300 100" preserveAspectRatio="none">{lines}</svg>
                <div class="plate-statistic-range"><span>{format_plate_statistic(range[0])}</span><span>{format_plate_statistic(range[1])}</span></div>
                <div class="plate-statistic-legend">{legend}</div>
            </div>
        }
    });
    view! {
        <div class="plate-statistic">
            {chart}
            <Show when=move || loading && missing><div class="plate-statistic-loading"><span class="busy">"●"</span>" Loading measurements…"</div></Show>
            {error.map(|message| view! { <div class="hint">{message}</div> })}
        </div>
    }
}

#[component]
fn PlateWellInspector(
    plate: PlateDetail,
    statistics: RwSignal<HashMap<String, GatePlotResponse>>,
    statistic_column: RwSignal<String>,
    statistic_loading: RwSignal<bool>,
    statistic_catalog_loading: RwSignal<bool>,
    statistic_error: RwSignal<Option<String>>,
    statistic_selected_wells: RwSignal<Vec<String>>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <aside class="plate-inspector">
            {move || {
                let selected = session.selected_plate_well.get();
                let well = selected.and_then(|(row, column)| plate.wells.iter().find(|well| well.row == row && well.column == column).cloned());
                match well {
                    None => view! { <div class="hint">"Select a populated well."</div> }.into_any(),
                    Some(well) => {
                        let heading = format!("Well {}{}", well.row, well.column);
                        let plots = statistics.get();
                        let primary_key = plate_well_key(&well.row, &well.column);
                        let mut selected_keys = statistic_selected_wells.get();
                        if selected_keys.is_empty() { selected_keys.push(primary_key); }
                        let statistic_series = selected_keys.into_iter().filter_map(|key| {
                            let label = key.split('\u{1f}').collect::<String>();
                            plots.get(&key).cloned().map(|plot| (label, plot))
                        }).collect::<Vec<_>>();
                        let statistic_pending = statistic_loading.get() || statistic_catalog_loading.get();
                        let statistic_message = statistic_error.get();
                        let statistic_view = (session.plate_display.get() == PlateDisplayMode::Statistics).then(|| view! {
                            <PlateStatisticHistogram column=statistic_column.get() series=statistic_series loading=statistic_pending error=statistic_message/>
                        });
                        view! {
                            <div><h2>{heading}</h2><div class="hint">{format!("{} field{}", well.fields.len(), if well.fields.len() == 1 { "" } else { "s" })}</div></div>
                            {statistic_view}
                            <div class="plate-field-list">
                                {well.fields.into_iter().map(|field| {
                                    let image = field.dataset.clone();
                                    let open_image = image.clone();
                                    let tracking = field.tracking.clone();
                                    let has_tracking = !tracking.is_empty();
                                    view! {
                                        <section class="plate-field-card">
                                            <div class="plate-field-preview">{image.clone().map(|dataset| view! { <PlateThumbnail dataset=dataset size=192/> })}</div>
                                            <button class="accent-button" disabled=open_image.is_none() on:click=move |_| if let Some(dataset) = open_image.clone() { session.open(dataset) }>"Open image"</button>
                                            <Show when=move || has_tracking>
                                                <div class="plate-overlay-list">
                                                    {tracking.clone().into_iter().map(|result| {
                                                        let detections = result.detections.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                                                        let tracks = result.tracks.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                                                        view! { <div class="plate-tracking-summary"><span>"Tracking"</span><span>{format!("{detections} detections")}</span><span>{format!("{tracks} tracks")}</span></div> }
                                                    }).collect_view()}
                                                </div>
                                            </Show>
                                        </section>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }
                }
            }}
        </aside>
    }
}

fn selected_job_output(
    root: RwSignal<String>,
    name: RwSignal<String>,
    replace: RwSignal<bool>,
) -> JobOutputTarget {
    let configured_root_id = root.get_untracked();
    if configured_root_id.is_empty() {
        JobOutputTarget::default()
    } else {
        JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name: name.get_untracked(),
            conflict_policy: if replace.get_untracked() {
                JobOutputConflictPolicy::Replace
            } else {
                JobOutputConflictPolicy::Fail
            },
        }
    }
}

fn short_id(value: &str) -> &str {
    value.get(..12).unwrap_or(value)
}

fn weighted_dice(values: &[newvolim_protocol::ModelEvaluationClass]) -> Option<f64> {
    let count = values.iter().map(|value| value.object_count).sum::<u64>();
    (count > 0).then(|| {
        values
            .iter()
            .map(|value| value.mean_dice * value.object_count as f64)
            .sum::<f64>()
            / count as f64
    })
}

#[derive(Clone)]
struct ActiveLearningItem {
    area_id: String,
    area_name: String,
    class_name: String,
    priority: f64,
    reason: String,
}

/// Derive a stable review queue from durable work areas. Low proposal confidence and substantial
/// manual correction dominate; the smaller class-frequency term keeps rare named annotation types
/// from disappearing when users work through a long queue.
fn active_learning_items(areas: Vec<SamWorkArea>) -> Vec<ActiveLearningItem> {
    let mut class_counts = HashMap::<u32, u64>::new();
    for area in &areas {
        for result in &area.published_results {
            if let Some(class) = &result.annotation_class {
                *class_counts.entry(class.class_id).or_default() += 1;
            }
        }
    }
    let largest_class = class_counts.values().copied().max().unwrap_or(1) as f64;
    let mut queue = Vec::new();
    for area in areas {
        if let Some(preview) = &area.preview {
            let accepted = area
                .published_results
                .iter()
                .any(|result| result.prompt_revision == preview.prompt_revision);
            if !accepted {
                let uncertainty =
                    1.0 - f64::from(preview.selected_score.unwrap_or(0.5)).clamp(0.0, 1.0);
                queue.push(ActiveLearningItem {
                    area_id: area.id.clone(),
                    area_name: area.name.clone(),
                    class_name: area
                        .active_class_id
                        .and_then(|id| {
                            area.label_schema
                                .as_ref()?
                                .classes
                                .iter()
                                .find(|class| class.class_id == id)
                        })
                        .map(|class| class.name.clone())
                        .unwrap_or_else(|| "Unassigned".into()),
                    priority: 0.55 + uncertainty * 0.45,
                    reason: format!(
                        "unaccepted proposal · uncertainty {:.0}%",
                        uncertainty * 100.0
                    ),
                });
            }
        }
        let mut latest =
            HashMap::<(String, u64), newvolim_protocol::SamWorkAreaPublishedResult>::new();
        for result in area.published_results.iter().cloned() {
            latest.insert((result.result_name.clone(), result.label_id), result);
        }
        for result in latest.into_values() {
            let uncertainty = 1.0 - f64::from(result.selected_score.unwrap_or(0.5)).clamp(0.0, 1.0);
            let edits = result.added_pixels.saturating_add(result.removed_pixels) as f64;
            let correction = edits / (result.foreground_voxels as f64 + edits).max(1.0);
            let (class_name, balance) = result
                .annotation_class
                .as_ref()
                .map(|class| {
                    let count = class_counts.get(&class.class_id).copied().unwrap_or(0) as f64;
                    (class.name.clone(), 1.0 - count / largest_class)
                })
                .unwrap_or_else(|| ("Unassigned".into(), 1.0));
            queue.push(ActiveLearningItem {
                area_id: area.id.clone(),
                area_name: area.name.clone(),
                class_name,
                priority: uncertainty * 0.45 + correction.min(1.0) * 0.45 + balance * 0.10,
                reason: format!(
                    "uncertainty {:.0}% · corrected {:.0}%",
                    uncertainty * 100.0,
                    correction.min(1.0) * 100.0
                ),
            });
        }
    }
    queue.sort_by(|left, right| {
        right
            .priority
            .total_cmp(&left.priority)
            .then(left.area_name.cmp(&right.area_name))
            .then(left.area_id.cmp(&right.area_id))
    });
    queue.truncate(50);
    queue
}

fn refresh_registration_channels(
    origin: String,
    datasets: Vec<String>,
    choices: RwSignal<Vec<String>>,
    selected: RwSignal<String>,
    revision: RwSignal<u64>,
) {
    let request_revision = revision.get_untracked().wrapping_add(1);
    revision.set(request_revision);
    choices.set(Vec::new());
    selected.set(String::new());
    if datasets.is_empty() || datasets.iter().any(String::is_empty) {
        return;
    }
    spawn_local(async move {
        let mut common: Option<Vec<String>> = None;
        for dataset in datasets {
            let Ok(layers) =
                get_json::<Vec<LayerChannelSummary>>(&channels_url(&origin, &dataset)).await
            else {
                return;
            };
            let names = layers
                .first()
                .map(|layer| {
                    layer
                        .channels
                        .iter()
                        .filter_map(|channel| channel.label.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            common = Some(match common {
                None => names,
                Some(old) => old
                    .into_iter()
                    .filter(|name| names.contains(name))
                    .collect(),
            });
        }
        if revision.get_untracked() != request_revision {
            return;
        }
        let common = common.unwrap_or_default();
        selected.set(common.first().cloned().unwrap_or_default());
        choices.set(common);
    });
}

fn indexed_strings(values: Vec<String>) -> Vec<(usize, String)> {
    values.into_iter().enumerate().collect()
}

#[derive(Clone, Debug, PartialEq)]
struct CollectionSourceDraft {
    dataset: String,
    table: String,
    identity_domain: String,
    radius_column: String,
}

#[component]
fn JobsPage() -> impl IntoView {
    let session = expect_context::<Session>();
    let selected_job_phase = RwSignal::new(None::<usize>);
    let initial_dataset = session
        .dataset
        .get_untracked()
        .or_else(|| session.datasets.get_untracked().into_iter().next())
        .unwrap_or_default();
    let selected_dataset = RwSignal::new(initial_dataset.clone());
    if !initial_dataset.is_empty() {
        session.refresh_annotation_snapshots(initial_dataset.clone());
    }
    let sam_channel = RwSignal::new(0_u32);
    let sam_timepoint = RwSignal::new(0_u32);
    let sam_points = RwSignal::new(32_u32);
    let sam_batch = RwSignal::new(32_u32);
    let sam_window = RwSignal::new(1024_u32);
    let sam_overlap = RwSignal::new(128_u32);
    let sam_minimum_area = RwSignal::new(0_u32);
    let sam_z_start = RwSignal::new(String::new());
    let sam_z_end = RwSignal::new(String::new());
    let sam_review_before_publish = RwSignal::new(true);
    let measure_label = RwSignal::new(String::new());
    let measure_result = RwSignal::new(String::new());
    let measure_channel = RwSignal::new(0_u32);
    let measure_timepoint = RwSignal::new(0_u32);
    let measure_replace = RwSignal::new(false);
    let cellpose_result = RwSignal::new("cellpose".to_owned());
    let cellpose_channel = RwSignal::new(0_u32);
    let stardist_result = RwSignal::new("stardist".to_owned());
    let stardist_channel = RwSignal::new(0_u32);
    let output_root = RwSignal::new(String::new());
    let output_name = RwSignal::new(String::new());
    let output_replace = RwSignal::new(false);
    let training_snapshot = RwSignal::new(String::new());
    let training_parent = RwSignal::new(String::new());
    let training_model_id = RwSignal::new("sam-custom".to_owned());
    let training_display_name = RwSignal::new("SAM custom".to_owned());
    let training_epochs = RwSignal::new(5_u32);
    let training_learning_rate = RwSignal::new(1e-5_f64);
    let training_weight_decay = RwSignal::new(1e-4_f64);
    let deployment_alias = RwSignal::new("interactive-default".to_owned());
    let deployment_revision = RwSignal::new(String::new());
    let registration_moving = RwSignal::new(vec![String::new()]);
    let registration_channels = RwSignal::new(Vec::<String>::new());
    let registration_channel = RwSignal::new(String::new());
    let registration_channel_revision = RwSignal::new(0_u64);
    let registration_level = RwSignal::new(6_usize);
    let collection_id = RwSignal::new("cross-dataset-analysis".to_owned());
    let collection_name = RwSignal::new("Cross-dataset analysis".to_owned());
    let collection_sources = RwSignal::new(vec![CollectionSourceDraft {
        dataset: initial_dataset,
        table: String::new(),
        identity_domain: String::new(),
        radius_column: String::new(),
    }]);
    let collection_measurements = RwSignal::new(String::new());
    let collection_embedding_method = RwSignal::new("umap".to_owned());
    let collection_embedding_features = RwSignal::new(String::new());
    let collection_embedding_x = RwSignal::new("umap_x".to_owned());
    let collection_embedding_y = RwSignal::new("umap_y".to_owned());
    let collection_umap_neighbors = RwSignal::new(15_usize);
    let collection_umap_min_dist = RwSignal::new(0.1_f32);
    let collection_umap_pca_dimensions = RwSignal::new(50_usize);
    let collection_embedding_dimensions = RwSignal::new(2_usize);
    let collection_pca_components = RwSignal::new(10_usize);
    let new_job_kind = RwSignal::new(String::new());
    view! {
        <div class="jobs-page">
            <div class="jobs-toolbar">
                <div>
                    <h1>"Jobs"</h1>
                    <Show when=move || session.readonly()>
                        <div class="hint readonly-note">"Read-only account: you can follow jobs but not run or change them."</div>
                    </Show>
                </div>
                <span class="spacer"></span>
                <label class="new-job-picker"><span>"New job"</span>
                    <select on:change=move |ev| {
                        let kind = event_target_value(&ev);
                        new_job_kind.set(kind.clone());
                        if !kind.is_empty() {
                            session.selected_job.set(None);
                        }
                        if kind == "register" {
                            if output_root.get_untracked().is_empty() {
                                if let Some(root) = session.job_output_roots.get_untracked().first() {
                                    output_root.set(root.id.clone());
                                }
                            }
                            if output_name.get_untracked().is_empty() {
                                output_name.set("merged_registered.ome.zarr".into());
                            }
                        }
                        if kind == "collection" {
                            if output_root.get_untracked().is_empty() {
                                if let Some(root) = session.job_output_roots.get_untracked().first() {
                                    output_root.set(root.id.clone());
                                }
                            }
                            output_name.set(format!("{}.rozt-analysis", collection_id.get_untracked()));
                        }
                    }>
                        <option value="">"Choose task…"</option>
                        <option value="sam" disabled=move || !session.job_definitions.get().iter().any(|definition| definition.id == "sam.whole-image")>"Whole-image SAM"</option>
                        <option value="cellpose" disabled=move || !session.job_definitions.get().iter().any(|definition| definition.id == "cellpose.segment")>"Cellpose"</option>
                        <option value="stardist" disabled=move || !session.job_definitions.get().iter().any(|definition| definition.id == "stardist.segment")>"StarDist"</option>
                        <option value="measure" disabled=move || !session.job_definitions.get().iter().any(|definition| definition.id == "labels.measure")>"Measure label objects"</option>
                        <option value="register" disabled=move || !session.job_definitions.get().iter().any(|definition| definition.id == "dataset.register-merge")>"Register and merge rounds"</option>
                        <option value="collection" disabled=move || !session.job_definitions.get().iter().any(|definition| definition.id == "analysis.build-collection")>"Build cross-dataset analysis"</option>
                        <option value="train" disabled=move || !session.job_definitions.get().iter().any(|definition| matches!(definition.id.as_str(), "model.train-sam-decoder" | "model.train-sam2-decoder"))>"Train SAM decoder"</option>
                    </select>
                </label>
                <button class="plain-button" on:click=move |_| { new_job_kind.set("models".into()); session.selected_job.set(None); }>"Models"</button>
                <button class="plain-button" on:click=move |_| { new_job_kind.set("review".into()); session.selected_job.set(None); }>"Review queue"</button>
                <button class="plain-button" on:click=move |_| session.refresh_jobs()>"Refresh"</button>
                <button class="plain-button danger" disabled=move || !session.jobs.get().iter().any(|job| job.state.terminal())
                    title="Remove completed job records and logs; published outputs remain"
                    on:click=move |_| session.clear_completed_jobs()>"Clear completed"</button>
            </div>
            <div class="jobs-layout">
                <div class="job-list">
                    <Show when=move || !session.jobs.get().is_empty() fallback=|| view! { <div class="jobs-empty">"No jobs yet."</div> }>
                        <For each=move || session.jobs.get() key=|job| job.id.clone() children=move |job| {
                            let id = job.id.clone();
                            let percent = if job.progress.total == 0 { 0 } else { (100 * job.progress.completed / job.progress.total).min(100) };
                            let timing = job_timing_summary(&job);
                            view! {
                                <button class="job-row" class:active=move || session.selected_job.get().as_ref().is_some_and(|detail| detail.summary.id == id) on:click={
                                    let id = job.id.clone();
                                    move |_| {
                                        new_job_kind.set(String::new());
                                        selected_job_phase.set(None);
                                        session.select_job(id.clone());
                                    }
                                }>
                                    <span class="job-main">
                                        <strong>{job.display_name.clone()}</strong>
                                        <span class="job-meta">{format!("{} · {} · {} · {} → {}", job.definition_id, job.backend, job.submitter,
                                            job.input_dataset, job_output_name(&job.output))}</span>
                                        <span class="job-message">{job.progress.message.clone()}</span>
                                        <span class="job-meta">{format!("{}{}", timing,
                                            job.last_heartbeat_at_ms.map(|at| format!(" · heartbeat {}", format_job_timestamp(at))).unwrap_or_default())}</span>
                                    </span>
                                    <span class=format!("job-state {}", job_state_name(job.state))>{job_state_name(job.state)}</span>
                                    <progress max="100" value=percent.to_string()></progress>
                                </button>
                            }
                        }/>
                    </Show>
                </div>
                <div class="job-detail">
                    <Show when=move || !new_job_kind.get().is_empty()>
                        <div class="job-new-detail">
                    <Show when=move || matches!(new_job_kind.get().as_str(), "sam" | "cellpose" | "stardist" | "measure" | "train" | "register" | "collection")>
                        <fieldset class="job-form-section">
                            <legend>"Input"</legend>
                            <p>"Choose the image this job reads. Registration uses this as the fixed reference round."</p>
                            <label class="job-wide-field">"Dataset"
                                <select on:change=move |ev| {
                                    let dataset = event_target_value(&ev);
                                    selected_dataset.set(dataset.clone());
                                    if new_job_kind.get_untracked() == "collection" {
                                        collection_sources.update(|sources| {
                                            if let Some(first) = sources.first_mut() { first.dataset = dataset.clone(); }
                                        });
                                    }
                                    if !dataset.is_empty() { session.refresh_annotation_snapshots(dataset.clone()); }
                                    if new_job_kind.get_untracked() == "register" {
                                        let mut datasets = vec![dataset];
                                        datasets.extend(registration_moving.get_untracked());
                                        refresh_registration_channels(session.origin.get_untracked(), datasets,
                                            registration_channels, registration_channel, registration_channel_revision);
                                    }
                                }>
                                    <option value="" prop:selected=move || selected_dataset.get().is_empty()>"Select dataset…"</option>
                                    <For each=move || session.datasets.get() key=|name| name.clone() children=move |name| {
                                        let selected_name = name.clone();
                                        view! { <option value=name.clone() prop:selected=move || selected_dataset.get() == selected_name>{name.clone()}</option> }
                                    }/>
                                </select>
                            </label>
                        </fieldset>
                    </Show>
                    <Show when=move || !session.job_output_roots.get().is_empty()
                        && matches!(new_job_kind.get().as_str(), "sam" | "cellpose" | "stardist" | "measure" | "register" | "collection")>
                        <fieldset class="job-form-section">
                            <legend>"Output"</legend>
                            <p>{move || match new_job_kind.get().as_str() { "register" => "A merged image is always written as a new dataset.", "collection" => "The analysis is published as a separate portable collection.", _ => "Store the result with the input image, or create a separate dataset copy." }}</p>
                        <div class="job-output-target">
                            <label>"Output"
                                <select on:change=move |ev| output_root.set(event_target_value(&ev))>
                                    <option value="" disabled=move || matches!(new_job_kind.get().as_str(), "register" | "collection")>{move || if matches!(new_job_kind.get().as_str(), "register" | "collection") { "Select output location…" } else { "Input dataset" }}</option>
                                    <For each=move || session.job_output_roots.get() key=|root| root.id.clone() children=move |root| view! {
                                        <option value=root.id.clone()>{root.display_name}</option>
                                    }/>
                                </select>
                            </label>
                            <Show when=move || !output_root.get().is_empty()>
                                <label>{move || if new_job_kind.get() == "collection" { "Collection directory" } else { "Dataset name" }}
                                    <input placeholder=move || if new_job_kind.get() == "collection" { "analysis.rozt-analysis" } else { "result.ome.zarr" } prop:value=move || output_name.get()
                                        on:input=move |ev| output_name.set(event_target_value(&ev))/>
                                </label>
                                <label><input type="checkbox" prop:checked=move || output_replace.get()
                                    on:change=move |ev| output_replace.set(event_target_checked(&ev))/>" Replace existing dataset"</label>
                            </Show>
                        </div>
                        </fieldset>
                    </Show>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| definition.id == "analysis.build-collection")>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "collection"><h2>"Build cross-dataset analysis"</h2>
                            <p class="job-form-intro">"Materialize compatible object tables from several images into one analysis collection. Compute PCA or UMAP from shared numeric features, or import existing coordinates."</p>
                            <fieldset class="job-form-section">
                                <legend>"Collection"</legend>
                                <div class="job-submit-grid">
                                    <label>"Stable ID"<input prop:value=move || collection_id.get() on:input=move |ev| collection_id.set(event_target_value(&ev))/></label>
                                    <label>"Display name"<input prop:value=move || collection_name.get() on:input=move |ev| collection_name.set(event_target_value(&ev))/></label>
                                </div>
                            </fieldset>
                            <fieldset class="job-form-section">
                                <legend>"Source object tables"</legend>
                                <p>"Add each dataset and native object table participating in the analysis. Identity domains distinguish equal numeric IDs belonging to different segmentations."</p>
                                <div class="job-round-list">
                                    <For each=move || { collection_sources.get().into_iter().enumerate().collect::<Vec<_>>() }
                                        key=|(index, _): &(usize, CollectionSourceDraft)| *index children=move |(index, source)| {
                                        view! { <div class="job-round-row collection-source-row">
                                            <label>"Dataset"<select on:change=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.dataset = event_target_value(&ev); })>
                                                <option value="">"Select dataset…"</option>
                                                <For each=move || session.datasets.get() key=|name| name.clone() children={ let chosen=source.dataset.clone(); move |name| { let selected=name==chosen; view!{<option value=name.clone() prop:selected=selected>{name.clone()}</option>} } }/>
                                            </select></label>
                                            <label>"Object table"<input placeholder="cells" prop:value=source.table.clone() on:input=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.table = event_target_value(&ev); })/></label>
                                            <label>"Identity domain"<input placeholder="labels/cells" prop:value=source.identity_domain.clone() on:input=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.identity_domain = event_target_value(&ev); })/></label>
                                            <label>"Radius column"<input placeholder="optional, e.g. radius" prop:value=source.radius_column.clone() on:input=move |ev| collection_sources.update(|sources| if let Some(source) = sources.get_mut(index) { source.radius_column = event_target_value(&ev); })/></label>
                                            <button class="plain-button" disabled=move || collection_sources.get().len() == 1 on:click=move |_| collection_sources.update(|sources| { if index < sources.len() { sources.remove(index); } })>"Remove"</button>
                                        </div> }
                                    }/>
                                    <button class="plain-button" on:click=move |_| collection_sources.update(|sources| sources.push(CollectionSourceDraft { dataset: String::new(), table: String::new(), identity_domain: String::new(), radius_column: String::new() }))>"Add source"</button>
                                </div>
                            </fieldset>
                            <fieldset class="job-form-section">
                                <legend>"Embedding and measurements"</legend>
                                <p>"Computed embeddings use one shared z-score normalization across every source. UMAP first reduces wide feature sets with PCA, then builds approximate nearest neighbours."</p>
                                <div class="job-submit-grid">
                                    <label>"Method"<select on:change=move |ev| {
                                        let method = event_target_value(&ev);
                                        collection_embedding_method.set(method.clone());
                                        match method.as_str() {
                                            "pca" => { collection_embedding_x.set("pca_1".into()); collection_embedding_y.set("pca_2".into()); }
                                            "umap" => { collection_embedding_x.set("umap_x".into()); collection_embedding_y.set("umap_y".into()); }
                                            _ => {}
                                        }
                                    }>
                                        <option value="umap">"Compute UMAP"</option>
                                        <option value="pca">"Compute PCA"</option>
                                        <option value="existing">"Use existing columns"</option>
                                    </select></label>
                                    <Show when=move || collection_embedding_method.get() != "existing">
                                        <label class="job-wide-field">"Feature columns"<input placeholder="area, mean_dapi, eccentricity" prop:value=move || collection_embedding_features.get()
                                            on:input=move |ev| collection_embedding_features.set(event_target_value(&ev))/></label>
                                    </Show>
                                    <Show when=move || collection_embedding_method.get() == "existing">
                                        <label>"Embedding X column"<input prop:value=move || collection_embedding_x.get() on:input=move |ev| collection_embedding_x.set(event_target_value(&ev))/></label>
                                        <label>"Embedding Y column"<input prop:value=move || collection_embedding_y.get() on:input=move |ev| collection_embedding_y.set(event_target_value(&ev))/></label>
                                    </Show>
                                    <Show when=move || collection_embedding_method.get() == "pca">
                                        <label>"Stored PCA components"<input type="number" min="2" max="64" prop:value=move || collection_pca_components.get().to_string()
                                            on:input=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<usize>() { collection_pca_components.set(value.clamp(2,64)); } } /></label>
                                    </Show>
                                    <Show when=move || collection_embedding_method.get() == "umap">
                                        <label>"UMAP dimensions"<select on:change=move |ev| collection_embedding_dimensions.set(event_target_value(&ev).parse().unwrap_or(2))>
                                            <option value="2" prop:selected=move || collection_embedding_dimensions.get()==2>"2D"</option>
                                            <option value="3" prop:selected=move || collection_embedding_dimensions.get()==3>"3D"</option>
                                        </select></label>
                                        <label>"Neighbours"<input type="number" min="2" prop:value=move || collection_umap_neighbors.get().to_string()
                                            on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { collection_umap_neighbors.set(value); }/></label>
                                        <label>"Minimum distance"<input type="number" min="0" step="0.01" prop:value=move || collection_umap_min_dist.get().to_string()
                                            on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { collection_umap_min_dist.set(value); }/></label>
                                        <label>"PCA preprocessing dimensions"<input type="number" min="2" prop:value=move || collection_umap_pca_dimensions.get().to_string()
                                            on:input=move |ev| if let Ok(value) = event_target_value(&ev).parse() { collection_umap_pca_dimensions.set(value); }/></label>
                                    </Show>
                                    <label class="job-wide-field">"Measurement columns"<input placeholder="area, mean_dapi, eccentricity" prop:value=move || collection_measurements.get() on:input=move |ev| collection_measurements.set(event_target_value(&ev))/></label>
                                </div>
                            </fieldset>
                            <button class="accent-button" disabled=move || session.readonly()
                                || collection_id.get().trim().is_empty() || collection_name.get().trim().is_empty()
                                || output_root.get().is_empty() || !output_name.get().ends_with(".rozt-analysis")
                                || collection_embedding_x.get().trim().is_empty() || collection_embedding_y.get().trim().is_empty()
                                || (collection_embedding_method.get() != "existing" && collection_embedding_features.get().trim().is_empty())
                                || (collection_embedding_method.get() == "pca" && collection_embedding_features.get().split(',').filter(|value| !value.trim().is_empty()).count() < collection_pca_components.get())
                                || (collection_embedding_method.get() == "umap" && collection_embedding_features.get().split(',').filter(|value| !value.trim().is_empty()).count() < collection_embedding_dimensions.get())
                                || collection_sources.get().is_empty() || collection_sources.get().iter().any(|source| source.dataset.is_empty() || source.table.trim().is_empty() || source.identity_domain.trim().is_empty())
                                on:click=move |_| {
                                    let drafts = collection_sources.get_untracked();
                                    let Some(first_dataset) = drafts.first().map(|source| source.dataset.clone()) else { return; };
                                    let sources = drafts.into_iter().map(|source| CollectionJobSource {
                                        dataset_id: DatasetId(source.dataset), table_id: newvolim_protocol::ObjectTableId(source.table),
                                        identity_domain: newvolim_protocol::IdentityDomain(source.identity_domain), identity_column: "label_id".into(),
                                        x_column: "centroid_x".into(), y_column: "centroid_y".into(), z_column: "centroid_z".into(),
                                        timepoint_column: None, bounds_columns: None,
                                        radius_column: (!source.radius_column.trim().is_empty()).then(|| source.radius_column.trim().to_owned()),
                                        fallback_radius: 4.0,
                                        locator_space: LocatorCoordinateSpace::Voxel, resolved_revision: None,
                                        resolved_image_metadata_revision: None,
                                        resolved_image_metadata: Default::default(),
                                    }).collect();
                                    let measurements = collection_measurements.get_untracked().split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect();
                                    let feature_columns = collection_embedding_features.get_untracked().split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect();
                                    let method = collection_embedding_method.get_untracked();
                                    let computation = match method.as_str() {
                                        "pca" => CollectionEmbeddingComputation::Pca { feature_columns },
                                        "umap" => CollectionEmbeddingComputation::Umap { feature_columns,
                                            n_neighbors: collection_umap_neighbors.get_untracked(), min_dist: collection_umap_min_dist.get_untracked(),
                                            spread: 1.0, epochs: None, pca_dimensions: collection_umap_pca_dimensions.get_untracked(), initialization_seed: 42 },
                                        _ => CollectionEmbeddingComputation::ExistingColumns,
                                    };
                                    let imported = matches!(&computation, CollectionEmbeddingComputation::ExistingColumns);
                                    let coordinate_names = match method.as_str() {
                                        "pca" => (1..=collection_pca_components.get_untracked()).map(|index| format!("pca_{index}")).collect::<Vec<_>>(),
                                        "umap" => (1..=collection_embedding_dimensions.get_untracked()).map(|index| format!("umap_{index}")).collect::<Vec<_>>(),
                                        _ => vec![collection_embedding_x.get_untracked(), collection_embedding_y.get_untracked()],
                                    };
                                    session.build_collection_job(first_dataset, BuildCollectionJobPayload {
                                        collection_id: CollectionId(collection_id.get_untracked()), display_name: collection_name.get_untracked(), sources,
                                        measurement_columns: measurements,
                                        embedding: CollectionJobEmbedding { id: EmbeddingId(method.clone()), display_name: method.to_uppercase(),
                                            x_column: coordinate_names[0].clone(), y_column: coordinate_names[1].clone(), z_column: coordinate_names.get(2).cloned(),
                                            additional_columns: coordinate_names.into_iter().skip(3).collect(),
                                            algorithm: imported.then(|| "external".into()), parameters: None, random_seed: None, computation },
                                        display_recipes: Vec::new(), dataset_display_recipes: Vec::new(),
                                    }, selected_job_output(output_root, output_name, output_replace));
                                }>"Build analysis collection"</button>
                        </div>
                    </Show>
                    <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "models"><h2>"Models"</h2>
                        <p class="job-form-intro">"Model versions are immutable. An alias gives an interactive tool or future job a stable name that can be moved to a newer revision. Archive hides a custom revision without deleting its files; built-in pretrained models cannot be archived."</p>
                        <div class="job-submit-grid">
                            <label>"Deployment alias"<input prop:value=move || deployment_alias.get()
                                on:input=move |ev| deployment_alias.set(event_target_value(&ev))/></label>
                            <label>"Revision"
                                <select on:change=move |ev| deployment_revision.set(event_target_value(&ev))>
                                    <option value="">"Select model revision"</option>
                                    <For each=move || {
                                        session.segmentation_models.get().into_iter()
                                            .filter(|model| !model.archived)
                                            .collect::<Vec<_>>()
                                    }
                                        key=|model| model.revision_id.clone() children=move |model| {
                                        let revision = model.revision_id.clone();
                                        view! { <option value=revision>{format!("{} · {}", model.display_name, short_id(&model.revision_id))}</option> }
                                    }/>
                                </select>
                            </label>
                            <button class="plain-button" disabled=move || session.readonly() || deployment_alias.get().trim().is_empty() || deployment_revision.get().is_empty()
                                on:click=move |_| session.set_model_alias(deployment_alias.get_untracked(), deployment_revision.get_untracked())>"Set alias"</button>
                        </div>
                        <div class="model-revision-list">
                            <For each=move || session.segmentation_models.get() key=|model| model.revision_id.clone() children=move |model| {
                                let model_id = model.model_id.clone();
                                let revision_id = model.revision_id.clone();
                                let archived = model.archived;
                                let pretrained = model.pretrained;
                                let aliases = if model.deployment_aliases.is_empty() { String::new() } else { format!(" · {}", model.deployment_aliases.join(", ")) };
                                let preview = model.evaluation.as_ref().and_then(|report| report.qualitative_preview.clone());
                                let evaluation = model.evaluation.as_ref().and_then(|report| {
                                    let candidate = weighted_dice(&report.candidate)?;
                                    let parent = weighted_dice(&report.parent)?;
                                    Some(format!(" · Dice {candidate:.3} (parent {parent:.3}) · {}", report.snapshot_id))
                                }).unwrap_or_default();
                                view! {
                                    <div class="model-revision-card">
                                        <div class="model-revision-row">
                                            <span>{format!("{} · {}{}{}{}", model.display_name, short_id(&model.revision_id), aliases, evaluation, if archived { " · archived" } else { "" })}</span>
                                            <button class="plain-button" disabled=move || session.readonly() || pretrained
                                                on:click=move |_| session.set_model_archived(model_id.clone(), revision_id.clone(), !archived)>
                                                {if archived { "Restore" } else { "Archive" }}
                                            </button>
                                        </div>
                                        {preview.map(|preview| view! {
                                            <div class="model-preview-strip">
                                                <figure><img src=preview.target_url alt="Held-out target label"/><figcaption>"Target"</figcaption></figure>
                                                <figure><img src=preview.parent_url alt="Parent model label"/><figcaption>"Parent"</figcaption></figure>
                                                <figure><img src=preview.candidate_url alt="Candidate model label"/><figcaption>"Candidate"</figcaption></figure>
                                                <span class="hint">{preview.sample_id}</span>
                                            </div>
                                        })}
                                    </div>
                                }
                            }/>
                        </div>
                    </div>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| definition.id == "dataset.register-merge")>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "register"><h2>"Register and merge rounds"</h2>
                            <p class="job-form-intro">"Align each round to the preceding round from their shared stain, chain the transforms back to the reference, and combine all channels into one OME-Zarr. This is the workflow used for 2079_merged_registered."</p>
                            <fieldset class="job-form-section">
                                <legend>"Rounds to align"</legend>
                                <p>"Add any number of moving rounds in acquisition order. Each round is registered to the preceding one."</p>
                                <div class="job-round-list">
                                    <For each=move || indexed_strings(registration_moving.get())
                                        key=|(index, selected): &(usize, String)| (*index, selected.clone()) children=move |(index, selected)| {
                                        view! { <div class="job-round-row">
                                            <label>{format!("Round {}", index + 2)}<select on:change=move |ev| {
                                                let value = event_target_value(&ev);
                                                registration_moving.update(|rounds| if let Some(round) = rounds.get_mut(index) { *round = value; });
                                                let mut datasets = vec![selected_dataset.get_untracked()];
                                                datasets.extend(registration_moving.get_untracked());
                                                refresh_registration_channels(session.origin.get_untracked(), datasets,
                                                    registration_channels, registration_channel, registration_channel_revision);
                                            }>
                                                <option value="" prop:selected=selected.is_empty()>"Select dataset…"</option>
                                                <For each=move || session.datasets.get() key=|name| name.clone() children={
                                                    let selected = selected.clone();
                                                    move |name| { let chosen = name == selected; view! { <option value=name.clone() prop:selected=chosen>{name.clone()}</option> } }
                                                }/>
                                            </select></label>
                                            <button class="plain-button" disabled=move || registration_moving.get().len() == 1 on:click=move |_| {
                                                registration_moving.update(|rounds| { if index < rounds.len() { rounds.remove(index); } });
                                                let mut datasets = vec![selected_dataset.get_untracked()];
                                                datasets.extend(registration_moving.get_untracked());
                                                refresh_registration_channels(session.origin.get_untracked(), datasets,
                                                    registration_channels, registration_channel, registration_channel_revision);
                                            }>"Remove"</button>
                                        </div> }
                                    }/>
                                    <button class="plain-button" on:click=move |_| {
                                        registration_moving.update(|rounds| rounds.push(String::new()));
                                        registration_channels.set(Vec::new());
                                        registration_channel.set(String::new());
                                    }>"Add round"</button>
                                </div>
                            </fieldset>
                            <fieldset class="job-form-section">
                                <legend>"Registration signal"</legend>
                                <p>"Only channel names present in every selected dataset are offered. ROZT validates the name and resolves its source index separately in every round before accepting the job."</p>
                                <label class="job-wide-field">"Channel"
                                    <select on:change=move |ev| registration_channel.set(event_target_value(&ev))>
                                        <option value="" prop:selected=move || registration_channel.get().is_empty()>
                                            {move || if registration_moving.get().iter().any(String::is_empty) { "Select all datasets first…" } else { "No common named channels" }}
                                        </option>
                                        <For each=move || registration_channels.get() key=|name| name.clone() children=move |name| {
                                            let selected_name = name.clone();
                                            view! { <option value=name.clone() prop:selected=move || registration_channel.get() == selected_name>{name.clone()}</option> }
                                        }/>
                                    </select>
                                </label>
                            </fieldset>
                            <details class="job-advanced"><summary>"Advanced registration settings"</summary>
                                <p>"The pyramid level controls estimation scale. Defaults match the established 2079 workflow."</p>
                                <div class="job-submit-grid">
                                    <label>"Pyramid level"<input type="number" min="0" prop:value=move || registration_level.get().to_string()
                                        on:change=move |ev| if let Ok(value) = event_target_value(&ev).parse() { registration_level.set(value); }/></label>
                                    <label>"Window"<input value="512" disabled/></label>
                                    <label>"Grid step"<input value="512" disabled/></label>
                                    <label>"Search radius"<input value="64" disabled/></label>
                                </div>
                            </details>
                            <button class="accent-button" disabled=move || session.readonly() || selected_dataset.get().is_empty()
                                || registration_moving.get().iter().any(String::is_empty) || registration_channel.get().is_empty()
                                || output_root.get().is_empty() || output_name.get().trim().is_empty()
                                on:click=move |_| {
                                    session.register_merge_job(selected_dataset.get_untracked(), RegisterMergeJobPayload {
                                        moving_datasets: registration_moving.get_untracked(), registration_channel: registration_channel.get_untracked(),
                                        resolved_channel_indices: None,
                                        level: registration_level.get_untracked(), window: 512, step: 512,
                                        maximum_shift: 64, bspline_grid: 6, bspline_lambda: 0.001, chunk_size: 512,
                                    }, selected_job_output(output_root, output_name, output_replace));
                                }>"Register and merge"</button>
                        </div>
                    </Show>
                    <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "review"><h2>"Active learning queue"</h2>
                        <Show
                            when=move || session.dataset.get().as_ref() == Some(&selected_dataset.get())
                            fallback=move || view! { <div class="hint">"Open this dataset to build its review queue from durable SAM work areas."</div> }
                        >
                            <div class="active-learning-list">
                                <For
                                    each=move || active_learning_items(session.sam_work_areas.get())
                                    key=|item| format!("{}:{}", item.area_id, item.reason)
                                    children=move |item| {
                                        let area_id = item.area_id.clone();
                                        view! {
                                            <div class="active-learning-row">
                                                <div>
                                                    <strong>{item.area_name}</strong>
                                                    <span>{format!(" · {} · priority {:.0}%", item.class_name, item.priority * 100.0)}</span>
                                                    <div class="hint">{item.reason}</div>
                                                </div>
                                                <button class="plain-button" on:click=move |_| {
                                                    let view = session.sam_work_areas.get_untracked().iter()
                                                        .find(|area| area.id == area_id)
                                                        .map(|area| match area.plane { OrthogonalPlane::Xy => ViewMode::Xy, OrthogonalPlane::Xz => ViewMode::Xz, OrthogonalPlane::Yz => ViewMode::Yz })
                                                        .unwrap_or(ViewMode::Xy);
                                                    session.select_sam_work_area(Some(area_id.clone()));
                                                    session.set_view_mode(view);
                                                    session.workspace_page.set(WorkspacePage::Dataset);
                                                    if let Some(dataset) = session.dataset.get_untracked() {
                                                        update_workspace_url(WorkspacePage::Dataset, Some(&dataset), None);
                                                    }
                                                }>"Review"</button>
                                            </div>
                                        }
                                    }
                                />
                                <Show when=move || active_learning_items(session.sam_work_areas.get()).is_empty()>
                                    <div class="hint">"No saved SAM proposals or accepted labels are available to rank yet."</div>
                                </Show>
                            </div>
                        </Show>
                    </div>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| matches!(definition.id.as_str(), "model.train-sam-decoder" | "model.train-sam2-decoder"))>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "train"><h2>"Train SAM decoder"</h2>
                            <p class="job-form-intro">"Create a new model revision from an immutable set of corrected labels. The parent supplies the encoder and starting decoder weights."</p>
                            <div class="job-submit-grid">
                                <label>"Snapshot"
                                    <select on:change=move |ev| training_snapshot.set(event_target_value(&ev))>
                                        <option value="">"Select immutable snapshot"</option>
                                        <For each=move || session.annotation_snapshots.get() key=|snapshot| snapshot.snapshot_id.clone() children=move |snapshot| {
                                            let id = snapshot.snapshot_id.clone();
                                            view! { <option value=id>{format!("{} · {} objects · {}", snapshot.name, snapshot.sample_count, snapshot.annotation_type_names.join(", "))}</option> }
                                        }/>
                                    </select>
                                </label>
                                <label>"Parent model"
                                    <select on:change=move |ev| training_parent.set(event_target_value(&ev))>
                                        <option value="">"Select model revision"</option>
                                        <For each=move || {
                                            session.segmentation_models.get().into_iter()
                                                .filter(|model| model.training_scopes.contains(&ModelTrainingScope::MaskDecoder))
                                                .collect::<Vec<_>>()
                                        }
                                            key=|model| model.revision_id.clone() children=move |model| {
                                            let revision = model.revision_id.clone();
                                            view! { <option value=revision>{model.display_name}</option> }
                                        }/>
                                    </select>
                                </label>
                                <label>"Model ID"<input prop:value=move || training_model_id.get()
                                    on:input=move |ev| training_model_id.set(event_target_value(&ev))/></label>
                                <label>"Display name"<input prop:value=move || training_display_name.get()
                                    on:input=move |ev| training_display_name.set(event_target_value(&ev))/></label>
                                <label>"Epochs"<input type="number" min="1" max="10000" prop:value=move || training_epochs.get().to_string()
                                    on:change=move |ev| set_u32_signal(training_epochs, &ev)/></label>
                                <label>"Learning rate"<input type="number" min="0" step="0.000001" prop:value=move || training_learning_rate.get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { training_learning_rate.set(value); } }/></label>
                                <label>"Weight decay"<input type="number" min="0" step="0.00001" prop:value=move || training_weight_decay.get().to_string()
                                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { training_weight_decay.set(value); } }/></label>
                            </div>
                            <div class="hint">"Snapshots preserve corrected labels, prompts, image settings, and user-named annotation types. The trained revision is installed only after evaluation and bundle validation succeed."</div>
                            <button class="accent-button"
                                disabled=move || session.readonly() || training_snapshot.get().is_empty() || training_parent.get().is_empty()
                                    || training_model_id.get().trim().is_empty() || training_display_name.get().trim().is_empty()
                                    || training_epochs.get() == 0 || training_learning_rate.get() <= 0.0 || training_weight_decay.get() < 0.0
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() {
                                        value if !value.is_empty() => value,
                                        _ => session.dataset.get_untracked().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() {
                                        session.train_sam_decoder_job(dataset, TrainSamDecoderJobPayload {
                                            snapshot_id: training_snapshot.get_untracked(),
                                            base_model_revision_id: training_parent.get_untracked(),
                                            output_model_id: training_model_id.get_untracked(),
                                            output_display_name: training_display_name.get_untracked(),
                                            epochs: training_epochs.get_untracked(),
                                            learning_rate: training_learning_rate.get_untracked(),
                                            weight_decay: training_weight_decay.get_untracked(),
                                            random_seed: 0,
                                            snapshot: None,
                                            base_model_family: None,
                                            base_runtime_id: None,
                                        });
                                    }
                                }>"Train model"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| definition.id == "sam.whole-image")>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "sam"><h2>"Whole-image SAM"</h2>
                            <p class="job-form-intro">"Segment a channel across a Z range with overlapping windows. Review keeps the result private until it is accepted."</p>
                            <div class="job-submit-grid">
                                <h3 class="job-grid-heading">"Image and result"</h3>
                                <label>"Result"<input aria-label="SAM result name" prop:value=move || session.sam_result_name.get() on:input=move |ev| session.sam_result_name.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || sam_channel.get().to_string() on:change=move |ev| set_u32_signal(sam_channel, &ev)/></label>
                                <label>"Time"<input type="number" min="0" prop:value=move || sam_timepoint.get().to_string() on:change=move |ev| set_u32_signal(sam_timepoint, &ev)/></label>
                                <h3 class="job-grid-heading">"Sampling"</h3>
                                <label>"Points/side"<input type="number" min="1" prop:value=move || sam_points.get().to_string() on:change=move |ev| set_u32_signal(sam_points, &ev)/></label>
                                <label>"Batch"<input type="number" min="1" prop:value=move || sam_batch.get().to_string() on:change=move |ev| set_u32_signal(sam_batch, &ev)/></label>
                                <h3 class="job-grid-heading">"Tiling and scope"</h3>
                                <label>"Window"<input type="number" min="256" max="2048" prop:value=move || sam_window.get().to_string() on:change=move |ev| set_u32_signal(sam_window, &ev)/></label>
                                <label>"Overlap"<input type="number" min="0" prop:value=move || sam_overlap.get().to_string() on:change=move |ev| set_u32_signal(sam_overlap, &ev)/></label>
                                <label>"Min area"<input type="number" min="0" prop:value=move || sam_minimum_area.get().to_string() on:change=move |ev| set_u32_signal(sam_minimum_area, &ev)/></label>
                                <label>"Z start"<input type="number" min="0" placeholder="first" prop:value=move || sam_z_start.get() on:input=move |ev| sam_z_start.set(event_target_value(&ev))/></label>
                                <label>"Z end"<input type="number" min="1" placeholder="last + 1" prop:value=move || sam_z_end.get() on:input=move |ev| sam_z_end.set(event_target_value(&ev))/></label>
                                <label><input type="checkbox" prop:checked=move || sam_review_before_publish.get()
                                    on:change=move |ev| sam_review_before_publish.set(event_target_checked(&ev))/>" Review before publishing"</label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.datasets.get().is_empty() || session.sam_result_name.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() {
                                        value if !value.is_empty() => value,
                                        _ => session.datasets.get_untracked().into_iter().next().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() { session.whole_image_sam_job(dataset, SamWholeImageJobPayload {
                                        result_name: session.sam_result_name.get_untracked(), channel: sam_channel.get_untracked(),
                                        timepoint: sam_timepoint.get_untracked(), points_per_side: sam_points.get_untracked(),
                                        points_per_batch: sam_batch.get_untracked(), window_size: sam_window.get_untracked(),
                                        overlap: sam_overlap.get_untracked(), minimum_area: sam_minimum_area.get_untracked(),
                                        z_start: sam_z_start.get_untracked().parse().ok(), z_end: sam_z_end.get_untracked().parse().ok(),
                                        review_before_publish: sam_review_before_publish.get_untracked(),
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Run whole-image SAM"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| definition.id == "cellpose.segment")>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "cellpose"><h2>"Cellpose"</h2>
                            <p class="job-form-intro">"Run the server-configured Cellpose model and save its instance labels and object table."</p>
                            <div class="job-submit-grid">
                                <label>"Result"<input prop:value=move || cellpose_result.get()
                                    on:input=move |ev| cellpose_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || cellpose_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(cellpose_channel, &ev)/></label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.datasets.get().is_empty() || cellpose_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() { value if !value.is_empty() => value,
                                        _ => session.datasets.get_untracked().into_iter().next().unwrap_or_default() };
                                    if !dataset.is_empty() { session.cellpose_job(dataset, CellposeJobPayload {
                                        result_name: cellpose_result.get_untracked(), channel: cellpose_channel.get_untracked(),
                                        halo: 64, blocks: vec![512,1024,2048], diameter: None,
                                        cellprob_threshold: 0.0, flow_threshold: 0.4, minimum_size: 15,
                                        batch_size: 8, empty_below: 0.0, replace: false,
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Run Cellpose"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| definition.id == "stardist.segment")>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "stardist"><h2>"StarDist"</h2>
                            <p class="job-form-intro">"Run the server-configured StarDist model and save its instance labels and object table."</p>
                            <div class="job-submit-grid">
                                <label>"Result"<input prop:value=move || stardist_result.get()
                                    on:input=move |ev| stardist_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || stardist_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(stardist_channel, &ev)/></label>
                            </div>
                            <button class="accent-button" disabled=move || session.readonly() || session.datasets.get().is_empty() || stardist_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() { value if !value.is_empty() => value,
                                        _ => session.datasets.get_untracked().into_iter().next().unwrap_or_default() };
                                    if !dataset.is_empty() { session.stardist_job(dataset, StardistJobPayload {
                                        result_name: stardist_result.get_untracked(), channel: stardist_channel.get_untracked(),
                                        halo: 64, blocks: vec![512,1024,2048], low: 0.0, high: 255.0,
                                        probability_threshold: None, nms_threshold: None,
                                        empty_below: 0.0, replace: false,
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Run StarDist"</button>
                        </div>
                    </Show>
                    <Show when=move || session.job_definitions.get().iter().any(|definition| definition.id == "labels.measure")>
                        <div class="job-submit-panel selected" class:hidden=move || new_job_kind.get() != "measure"><h2>"Measure label objects"</h2>
                            <p class="job-form-intro">"Read an existing label image and create a spatial object table with per-object measurements from the chosen intensity channel."</p>
                            <div class="job-submit-grid">
                                <label>"Label result"<input placeholder="cellpose" prop:value=move || measure_label.get()
                                    on:input=move |ev| measure_label.set(event_target_value(&ev))/></label>
                                <label>"Table result"<input placeholder="cellpose-measurements" prop:value=move || measure_result.get()
                                    on:input=move |ev| measure_result.set(event_target_value(&ev))/></label>
                                <label>"Channel"<input type="number" min="0" prop:value=move || measure_channel.get().to_string()
                                    on:change=move |ev| set_u32_signal(measure_channel, &ev)/></label>
                                <label>"Time"<input type="number" min="0" prop:value=move || measure_timepoint.get().to_string()
                                    on:change=move |ev| set_u32_signal(measure_timepoint, &ev)/></label>
                                <label><input type="checkbox" prop:checked=move || measure_replace.get()
                                    on:change=move |ev| measure_replace.set(event_target_checked(&ev))/>" Replace existing table"</label>
                            </div>
                            <button class="accent-button" disabled=move || session.datasets.get().is_empty()
                                || measure_label.get().trim().is_empty() || measure_result.get().trim().is_empty()
                                || (!output_root.get().is_empty() && output_name.get().trim().is_empty())
                                on:click=move |_| {
                                    let dataset = match selected_dataset.get_untracked() {
                                        value if !value.is_empty() => value,
                                        _ => session.datasets.get_untracked().into_iter().next().unwrap_or_default(),
                                    };
                                    if !dataset.is_empty() { session.measure_labels_job(dataset, MeasureLabelsJobPayload {
                                        label_name: measure_label.get_untracked(), result_name: measure_result.get_untracked(),
                                        channel: measure_channel.get_untracked(), timepoint: measure_timepoint.get_untracked(),
                                        replace: measure_replace.get_untracked(),
                                    }, selected_job_output(output_root, output_name, output_replace)); }
                                }>"Measure labels"</button>
                        </div>
                    </Show>
                        </div>
                    </Show>
                    <Show when=move || new_job_kind.get().is_empty()>
                    {move || session.selected_job.get().map(|detail| {
                        let id_cancel = detail.summary.id.clone();
                        let id_pause = detail.summary.id.clone();
                        let id_resume = detail.summary.id.clone();
                        let id_approve = detail.summary.id.clone();
                        let id_reject = detail.summary.id.clone();
                        let id_preview = detail.summary.id.clone();
                        let id_retry = detail.summary.id.clone();
                        let id_retry_cleanup = detail.summary.id.clone();
                        let id_clear = detail.summary.id.clone();
                        let id_stdout = detail.summary.id.clone();
                        let id_stderr = detail.summary.id.clone();
                        let terminal = detail.summary.state.terminal();
                        let awaiting_review = detail.summary.state == JobLifecycleState::AwaitingReview;
                        let previewable = detail.summary.definition_id == "sam.whole-image"
                            && matches!(detail.summary.state, JobLifecycleState::Starting
                                | JobLifecycleState::Running | JobLifecycleState::Paused
                                | JobLifecycleState::AwaitingReview);
                        let preview_button = previewable.then(|| view! {
                            <button class="plain-button" on:click=move |_| session.open_job_label_preview(id_preview.clone())>"Preview in viewer"</button>
                        });
                        let review_buttons = awaiting_review.then(|| view! {
                            <button class="accent-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_approve.clone(), "approve")>"Publish"</button>
                            <button class="plain-button danger" disabled=move || session.readonly() on:click=move |_| session.job_action(id_reject.clone(), "reject")>"Reject"</button>
                        });
                        let supports_pause = session.job_definitions.get_untracked().iter().any(|definition|
                            definition.id == detail.summary.definition_id && definition.supports_pause);
                        let pause_button = (supports_pause && detail.summary.state == JobLifecycleState::Running).then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_pause.clone(), "pause")>"Pause"</button>
                        });
                        let resume_button = (supports_pause && detail.summary.state == JobLifecycleState::Paused).then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_resume.clone(), "resume")>"Resume"</button>
                        });
                        let cleanup_failed = detail.summary.state == JobLifecycleState::CleanupFailed;
                        let training_retry = matches!(detail.summary.definition_id.as_str(), "model.train-sam-decoder" | "model.train-sam2-decoder");
                        let retry_label = if training_retry {
                            "Resume / retry"
                        } else {
                            "Retry"
                        };
                        let cancelling = matches!(detail.summary.state,
                            JobLifecycleState::Cancelling | JobLifecycleState::Cleaning | JobLifecycleState::CleanupFailed);
                        let succeeded = detail.summary.state == JobLifecycleState::Succeeded;
                        let cancel_button = (!terminal && !cancelling).then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_cancel.clone(), "cancel")>"Cancel"</button>
                        });
                        let retry_button = (terminal && !succeeded).then(|| view! {
                            <button class="plain-button" title=if training_retry { "Continues from the latest completed epoch when a checkpoint is available" } else { "Submit this job again" } disabled=move || session.readonly() on:click=move |_| session.job_action(id_retry.clone(), "retry")>{retry_label}</button>
                        });
                        let has_result = detail.result.is_some();
                        let can_open_result = has_result && detail.summary.state == JobLifecycleState::Succeeded && detail.summary.definition_id != "movie.render";
                        let movie_artifact = (detail.summary.definition_id == "movie.render" && detail.summary.state == JobLifecycleState::Succeeded)
                            .then(|| detail.result.as_ref()?.get("artifact")?.as_str()?.strip_prefix("artifacts/").map(str::to_owned)).flatten();
                        let movie_download = movie_artifact.as_ref().map(|name| job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, name));
                        let movie_manifest = movie_artifact.as_ref().map(|_| job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, "movie.json"));
                        let movie_poster = movie_artifact.as_ref().map(|_| job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, "poster.png"));
                        let movie_live_preview = (detail.summary.definition_id == "movie.render" && !terminal).then(|| {
                            format!("{}?v={}", job_artifact_url(&session.origin.get_untracked(), &detail.summary.id, "preview.png"), detail.summary.progress.completed)
                        });
                        let result_text = detail.result.as_ref().map(|result| serde_json::to_string_pretty(result).unwrap_or_default());
                        let has_result_text = result_text.is_some();
                        let output_dataset = StoredValue::new(
                            detail
                                .result
                                .as_ref()
                                .and_then(|result| result.get("outputDataset"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or(&detail.summary.input_dataset)
                                .to_owned(),
                        );
                        let lifecycle = detail.lifecycle.clone();
                        let cleanup = detail.cleanup.clone();
                        let viewer_links = detail.viewer_links.clone();
                        let viewer_links_view = (!viewer_links.is_empty()).then(|| view! {
                            <section class="job-viewer-links">
                                <h3>"View results"</h3>
                                <div class="row">{viewer_links.into_iter().map(|link| {
                                    if let Some(url)=link.shared_view_url { view!{<a class="accent-button" href=url>{link.label}</a>}.into_any() }
                                    else if let Some(collection)=link.collection_id { view!{<button class="accent-button" on:click=move |_|session.open_collection(collection.clone())>{link.label}</button>}.into_any() }
                                    else { let dataset=link.dataset_id; view!{<button class="accent-button" on:click=move |_|session.open(dataset.clone())>{link.label}</button>}.into_any() }
                                }).collect_view()}</div>
                            </section>
                        });
                        let retry_cleanup_button = cleanup_failed.then(|| view! {
                            <button class="plain-button" disabled=move || session.readonly() on:click=move |_| session.job_action(id_retry_cleanup.clone(), "retry-cleanup")>"Retry cleanup"</button>
                        });
                        let cleanup_view = cleanup.map(|status| {
                            let removed_count = status.removed_artifacts.len();
                            let owned_count = status.owned_artifacts.len();
                            let remaining = (!status.remaining_artifacts.is_empty()).then(|| {
                                let artifacts = status.remaining_artifacts;
                                view! {
                                    <div class="error">"Still present or unverified:"</div>
                                    <ul>{artifacts.into_iter().map(|artifact| view! { <li><code>{artifact}</code></li> }).collect_view()}</ul>
                                }
                            });
                            let cleanup_error = status.error.map(|error| view! { <div class="error">{error}</div> });
                            view! {
                                <section class="job-cleanup-detail">
                                    <h3>"Cancellation cleanup"</h3>
                                    <div class="hint">{format!("{removed_count} of {owned_count} owned artifacts removed")}</div>
                                    {remaining}
                                    {cleanup_error}
                                </section>
                            }
                        });
                        view! {
                            <div class="job-detail-header">
                                <div><h2>{detail.summary.display_name.clone()}</h2><code>{detail.summary.id.clone()}</code></div>
                                <span class="spacer"></span>
                                {preview_button}
                                {review_buttons}
                                {pause_button}
                                {resume_button}
                                {cancel_button}
                                {retry_cleanup_button}
                                {retry_button}
                                <button class="plain-button danger" disabled=!terminal || session.readonly_untracked() on:click=move |_| session.clear_job(id_clear.clone())>"Clear"</button>
                            </div>
                            <dl class="job-facts">
                                <dt>"State"</dt><dd>{job_state_name(detail.summary.state)}</dd>
                                <dt>"Phase"</dt><dd>{detail.summary.progress.phase.clone()}</dd>
                                <dt>"Dataset"</dt><dd>{detail.summary.input_dataset.clone()}</dd>
                                <dt>"Profile"</dt><dd>{detail.summary.resources.profile_id.clone()}</dd>
                                <dt>"Backend"</dt><dd>{detail.summary.resources.backend.clone()}</dd>
                                <dt>"CPU / GPU"</dt><dd>{format!("{} / {}{}", detail.summary.resources.cpus_per_node,
                                    detail.summary.resources.gpus_per_node, detail.summary.resources.gpu_kind.as_ref().map(|kind| format!(" ({kind})")).unwrap_or_default())}</dd>
                                <dt>"Memory ceiling"</dt><dd>{format_bytes(detail.summary.resources.maximum_memory_per_node)}</dd>
                                <dt>"Scratch"</dt><dd>{format_bytes(detail.summary.resources.scratch_bytes)}</dd>
                                <dt>"Wall time"</dt><dd>{format!("{} s", detail.summary.resources.wall_time_seconds)}</dd>
                                <dt>"Submitted"</dt><dd>{format_job_timestamp(detail.summary.submitted_at_ms)}</dd>
                                <dt>"Started"</dt><dd>{detail.summary.started_at_ms.map(format_job_timestamp).unwrap_or_else(|| "waiting".into())}</dd>
                                <dt>"Finished"</dt><dd>{detail.summary.finished_at_ms.map(format_job_timestamp).unwrap_or_else(|| "—".into())}</dd>
                                <dt>"Last heartbeat"</dt><dd>{detail.summary.last_heartbeat_at_ms.map(format_job_timestamp).unwrap_or_else(|| "—".into())}</dd>
                            </dl>
                            {viewer_links_view}
                            {cleanup_view}
                            {movie_download.map(|download| view! {
                                <section class="job-movie-result">
                                    <h3>"Rendered movie"</h3>
                                    {movie_poster.map(|poster| view!{<img src=poster alt="First movie frame"/>})}
                                    <div class="row"><a class="accent-button" href=download download>"Download movie"</a>{movie_manifest.map(|manifest|view!{<a class="plain-button" href=manifest download>"Download manifest"</a>})}</div>
                                </section>
                            })}
                            {movie_live_preview.map(|preview| view! {
                                <section class="job-movie-result">
                                    <h3>"Current rendered frame"</h3>
                                    <img src=preview alt="Most recently completed movie frame"/>
                                </section>
                            })}
                            {move || session.selected_job_progress.get().map(|progress| {
                                let eta = progress.eta_ms.map(|ms| format!(" · ETA {}", format_duration_ms(ms))).unwrap_or_default();
                                let selected = selected_job_phase.get();
                                let phase = selected
                                    .and_then(|wanted| progress.phases.iter().find(|phase| phase.phase == wanted).cloned())
                                    .or_else(|| progress.phases.last().cloned());
                                let phase_options = progress.phases.iter().map(|phase| phase.phase).collect::<Vec<_>>();
                                let default_phase = phase_options.last().copied();
                                let has_multiple_phases = phase_options.len() > 1;
                                view! {
                                    <section class="job-progress-detail">
                                        <div class="job-section-heading">
                                            <h3>{format!("Blockflow progress · {:.1}% · elapsed {}{eta}", progress.percent * 100.0, format_duration_ms(progress.elapsed_ms))}</h3>
                                            <Show when=move || has_multiple_phases>
                                                <label>"Phase "
                                                    <select on:change=move |event| selected_job_phase.set(event_target_value(&event).parse().ok())>
                                                        {phase_options.clone().into_iter().map(|phase| view! {
                                                            <option value=phase.to_string() selected=move || selected_job_phase.get().or(default_phase) == Some(phase)>{phase}</option>
                                                        }).collect_view()}
                                                    </select>
                                                </label>
                                            </Show>
                                        </div>
                                        {phase.map(|phase| {
                                            let (columns, tiles) = aggregate_job_tiles(&phase);
                                            view! {
                                                <div class="job-chunk-grid" style=format!("--job-grid-columns:{columns}")>
                                                    {tiles.into_iter().map(|(index,state)| view! {
                                                        <span class=format!("job-chunk {}", job_tile_state_name(state))
                                                            style=format!("grid-column:{};grid-row:{}",index[0]+1,index[1]+1)
                                                            title=format!("x={} y={} · {}",index[0],index[1],job_tile_state_name(state))></span>
                                                    }).collect_view()}
                                                </div>
                                                <div class="hint">{format!("Phase {} · {}/{} blocks{}", phase.phase, phase.completed, phase.total,
                                                    if progress.detail_complete { "" } else { " · detail truncated" })}</div>
                                            }.into_any()
                                        })}
                                    </section>
                                }.into_any()
                            })}
                            <details class="job-log-section"><summary>"Output"</summary>
                                <Show when=move || can_open_result>
                                    <button class="accent-button" on:click=move |_| session.open(output_dataset.get_value())>"Open published dataset"</button>
                                    <button class="plain-button" on:click=move |_| session.refresh_features()>"Refresh dataset layers"</button>
                                </Show>
                                <Show when=move || has_result_text>
                                    <pre>{result_text.clone().unwrap_or_default()}</pre>
                                </Show>
                            </details>
                            <details class="job-log-section">
                                <summary>"Standard output"</summary>
                                <div class="job-section-heading">
                                    <button class="plain-button" on:click=move |_| session.download_job_log(id_stdout.clone(), "stdout")>"Download"</button>
                                </div>
                                <pre>{move || session.selected_job_stdout.get()}</pre>
                            </details>
                            <details class="job-log-section">
                                <summary>"Standard error"</summary>
                                <div class="job-section-heading">
                                    <button class="plain-button" on:click=move |_| session.download_job_log(id_stderr.clone(), "stderr")>"Download"</button>
                                </div>
                                <Show when=move || !session.selected_job_stderr.get().is_empty() fallback=|| view! { <div class="hint">"No error output."</div> }>
                                    <pre class="error">{move || session.selected_job_stderr.get()}</pre>
                                </Show>
                            </details>
                            <details open><summary>"Blockflow events"</summary>
                                <ol class="job-event-list">{move || session.selected_job_events.get().into_iter().map(|event| {
                                    let kind = event.get("type").and_then(|value| value.as_str()).unwrap_or("event").to_owned();
                                    let detail = serde_json::to_string(&event).unwrap_or_default();
                                    view! { <li><strong>{kind}</strong><code>{detail}</code></li> }
                                }).collect_view()}</ol>
                            </details>
                            <details open><summary>"Timeline"</summary>
                                <ol class="job-timeline">{lifecycle.into_iter().map(|event| {
                                    let at = event.get("atMs").and_then(|value| value.as_u64()).map(|value| value.to_string()).unwrap_or_default();
                                    let state = event.get("state").and_then(|value| value.as_str()).unwrap_or("event").to_owned();
                                    let message = event.get("message").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                                    view! { <li><time>{at}</time><strong>{state}</strong><span>{message}</span></li> }
                                }).collect_view()}</ol>
                            </details>
                            <details><summary>"Manifest"</summary><pre>{serde_json::to_string_pretty(&detail.manifest).unwrap_or_default()}</pre></details>
                        }.into_any()
                    }).unwrap_or_else(|| view! { <div class="jobs-empty">"Select a job to inspect its progress, logs, and manifest."</div> }.into_any())}
                    </Show>
                </div>
            </div>
        </div>
    }
}

fn set_u32_signal(signal: RwSignal<u32>, event: &web_sys::Event) {
    if let Ok(value) = event_target_value(event).parse() {
        signal.set(value);
    }
}

fn format_duration_ms(milliseconds: u64) -> String {
    let seconds = milliseconds / 1_000;
    let hours = seconds / 3_600;
    let minutes = seconds % 3_600 / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

fn format_job_timestamp(milliseconds: u64) -> String {
    js_sys::Date::new(&JsValue::from_f64(milliseconds as f64))
        .to_locale_string("en-GB", &JsValue::UNDEFINED)
        .as_string()
        .unwrap_or_else(|| milliseconds.to_string())
}

fn job_timing_summary(job: &JobSummary) -> String {
    let now = js_sys::Date::now().max(0.0) as u64;
    let queued_until = job.started_at_ms.or(job.finished_at_ms).unwrap_or(now);
    let queue = format_duration_ms(queued_until.saturating_sub(job.submitted_at_ms));
    let mut parts = vec![format!("queued {queue}")];
    if let Some(started) = job.started_at_ms {
        let run_until = job.finished_at_ms.unwrap_or(now);
        parts.push(format!(
            "run {}",
            format_duration_ms(run_until.saturating_sub(started))
        ));
    }
    parts.push(format!(
        "submitted {}",
        format_job_timestamp(job.submitted_at_ms)
    ));
    parts.join(" · ")
}

fn job_output_name(output: &JobOutputTarget) -> String {
    match output {
        JobOutputTarget::InInputDataset { group_name, .. } => group_name
            .as_deref()
            .map(|name| format!("input dataset/{name}"))
            .unwrap_or_else(|| "input dataset".into()),
        JobOutputTarget::SeparateDataset {
            configured_root_id,
            relative_name,
            ..
        } => format!("{configured_root_id}:{relative_name}"),
    }
}

fn job_state_name(state: JobLifecycleState) -> &'static str {
    match state {
        JobLifecycleState::Accepted => "accepted",
        JobLifecycleState::Starting => "starting",
        JobLifecycleState::Running => "running",
        JobLifecycleState::Paused => "paused",
        JobLifecycleState::AwaitingReview => "awaiting-review",
        JobLifecycleState::Cancelling => "cancelling",
        JobLifecycleState::Cleaning => "cleaning",
        JobLifecycleState::CleanupFailed => "cleanup-failed",
        JobLifecycleState::Cancelled => "cancelled",
        JobLifecycleState::Succeeded => "succeeded",
        JobLifecycleState::Failed => "failed",
        JobLifecycleState::Lost => "lost",
    }
}

fn job_tile_state_name(state: JobTileState) -> &'static str {
    match state {
        JobTileState::Pending => "pending",
        JobTileState::Running => "running",
        JobTileState::Computed => "computed",
        JobTileState::ShortCircuited => "short-circuited",
    }
}

fn aggregate_job_tiles(phase: &JobPhaseProgress) -> (usize, Vec<([usize; 2], JobTileState)>) {
    use std::collections::BTreeMap;
    let rank = |state| match state {
        JobTileState::Pending => 0,
        JobTileState::Running => 1,
        JobTileState::ShortCircuited => 2,
        JobTileState::Computed => 3,
    };
    let mut aggregate = BTreeMap::<[usize; 2], JobTileState>::new();
    for tile in &phase.tiles {
        let index = [tile.index[0], tile.index[1]];
        aggregate
            .entry(index)
            .and_modify(|state| {
                // Aggregate z by the least complete state, making a partially processed column
                // visible rather than letting one finished slice hide it.
                if rank(tile.state) < rank(*state) {
                    *state = tile.state;
                }
            })
            .or_insert(tile.state);
    }
    let columns = aggregate
        .keys()
        .map(|index| index[0] + 1)
        .max()
        .unwrap_or(1);
    (columns, aggregate.into_iter().collect())
}

fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }
}

enum DatasetBrowserRow {
    Folder {
        name: String,
        key: String,
        depth: usize,
        open: bool,
        plate: Option<PlateListEntry>,
        descendant_plate_count: usize,
    },
    Dataset {
        entry: DatasetListEntry,
        depth: usize,
    },
}

fn dataset_browser_rows(
    mut entries: Vec<DatasetListEntry>,
    expanded: &HashSet<String>,
    plates: &[PlateListEntry],
) -> Vec<DatasetBrowserRow> {
    entries.sort_by(|left, right| left.path.cmp(&right.path).then(left.name.cmp(&right.name)));
    let mut rows = Vec::new();
    let mut emitted = HashSet::new();
    for entry in entries {
        let folders = entry.path[..entry.path.len().saturating_sub(1)].to_vec();
        let mut visible = true;
        for (depth, name) in folders.iter().enumerate() {
            let key = folders[..=depth].join("/");
            let open = expanded.contains(&key);
            if visible && emitted.insert(key.clone()) {
                let folder_path = &folders[..=depth];
                let plate = plates
                    .iter()
                    .find(|plate| plate.path.as_slice() == folder_path)
                    .cloned();
                let descendant_plate_count = plates
                    .iter()
                    .filter(|plate| plate.path.starts_with(folder_path))
                    .count();
                rows.push(DatasetBrowserRow::Folder {
                    name: name.clone(),
                    key,
                    depth,
                    open,
                    plate,
                    descendant_plate_count,
                });
            }
            visible &= open;
        }
        if visible {
            rows.push(DatasetBrowserRow::Dataset {
                depth: folders.len(),
                entry,
            });
        }
    }
    rows
}

#[component]
fn PaneSplitDivider(axis: SplitAxis, id: PaneSplitId) -> impl IntoView {
    let session = expect_context::<Session>();
    let dragging = StoredValue::new(false);
    let update = move |ev: &web_sys::PointerEvent| {
        if !dragging.get_value() {
            return;
        }
        let Some(parent) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
            .and_then(|element| element.parent_element())
        else {
            return;
        };
        let rect = parent.get_bounding_client_rect();
        let ratio = match axis {
            SplitAxis::Horizontal => (ev.client_x() as f64 - rect.left()) / rect.width().max(1.0),
            SplitAxis::Vertical => (ev.client_y() as f64 - rect.top()) / rect.height().max(1.0),
        }
        .clamp(0.2, 0.8);
        match id {
            PaneSplitId::Analysis => session.analysis_split_ratio.set(ratio),
            PaneSplitId::GridX => session.grid_split_ratio.update(|ratios| ratios[0] = ratio),
            PaneSplitId::GridY => session.grid_split_ratio.update(|ratios| ratios[1] = ratio),
        }
    };
    let persist = move || {
        let Ok(Some(storage)) = window().local_storage() else {
            return;
        };
        match id {
            PaneSplitId::Analysis => {
                let _ = storage.set_item(
                    "rozt.analysisSplitRatio",
                    &session.analysis_split_ratio.get_untracked().to_string(),
                );
            }
            PaneSplitId::GridX | PaneSplitId::GridY => {
                let ratios = session.grid_split_ratio.get_untracked();
                let _ = storage.set_item("rozt.gridSplitX", &ratios[0].to_string());
                let _ = storage.set_item("rozt.gridSplitY", &ratios[1].to_string());
            }
        }
    };
    view! {
        <div class="pane-split-divider" class:vertical=axis==SplitAxis::Vertical
            on:pointerdown=move |ev| { dragging.set_value(true); if let Some(target)=ev.current_target().and_then(|target|target.dyn_into::<web_sys::Element>().ok()){let _=target.set_pointer_capture(ev.pointer_id());} }
            on:pointermove=move |ev|update(&ev)
            on:pointerup=move |_|{dragging.set_value(false);persist();session.relayout()}
            on:pointercancel=move |_|dragging.set_value(false)></div>
    }
}

fn pane_layout_view(layout: PaneLayout) -> AnyView {
    match layout {
        PaneLayout::Leaf { id, content } => {
            let content = match content {
                PaneContent::Slice(plane) => view! { <OrthoPane plane=plane/> }.into_any(),
                PaneContent::Volume3D => view! { <VolumePane/> }.into_any(),
                PaneContent::GateEditor => view! { <GatePanel/> }.into_any(),
                PaneContent::LineProfile => view! { <LineProfilePanel/> }.into_any(),
                PaneContent::Lineage => view! { <LineagePanel/> }.into_any(),
                PaneContent::TimeSeries => view! { <TimeSeriesPanel/> }.into_any(),
                PaneContent::MovieEditor => view! { <MoviePane/> }.into_any(),
                PaneContent::Empty => view! { <section class="pane"><div class="pane-empty">"Empty pane"</div></section> }.into_any(),
            };
            view! { <div class="pane-leaf" data-pane-id=id.0>{content}</div> }.into_any()
        }
        PaneLayout::Split {
            id,
            axis,
            ratio,
            first,
            second,
        } => {
            let first = pane_layout_view(*first);
            let second = pane_layout_view(*second);
            view! {
                <div class="pane-split" class:vertical=axis==SplitAxis::Vertical style=format!("--split-ratio:{}%",ratio*100.0)>
                    <div class="pane-split-child first">{first}</div>
                    <div class="pane-split-child second">{second}</div>
                    <PaneSplitDivider axis=axis id=id/>
                </div>
            }.into_any()
        }
    }
}

#[component]
fn ViewerShell() -> impl IntoView {
    let session = expect_context::<Session>();
    let is_2d = move || session.voxel_shape.get().is_some_and(|shape| shape[2] == 1);
    view! {
        <div class="viewer-shell">
            <Ribbon/>
            <div class="viewer-row">
                <div
                    class="viewer-area"
                >
                    <div class="pane-layout">{move||pane_layout_view(session.pane_layout())}</div>
                    <ObjectContextMenuView/>
                    <SamAreaContextMenuView/>
                </div>
                <YAxisSlider/>
            </div>
            <AxisSliders/>
            <Show when=move || session.pane_preset.get() != PanePreset::TwoDProfile>
                <LineProfilePanel/>
            </Show>
            <Show when=move||session.review_undo_toast.get().is_some()>
                {move||session.review_undo_toast.get().map(|(name,id)|{let restore_name=name.clone();view!{<div class="undo-toast"><span>{format!("Deleted {name} ID {id}")}</span><button on:click=move|_|session.mutate_object_review(restore_name.clone(),vec![id],ReviewOperation::Restore)>"Undo"</button><button aria-label="Dismiss" on:click=move|_|session.review_undo_toast.set(None)>"×"</button></div>}})}
            </Show>
            <div class="status-bar">
                <span class:busy=move || session.busy.get()>{move || if session.busy.get() { "●" } else { "○" }}</span>
                <span>{move || session.status.get()}</span>
                <Show when=move || session.feature_loading.get()>
                    <span class="readout busy">"Loading labels and detections…"</span>
                </Show>
                <Show when=move || session.annotation_loading.get()>
                    <span class="readout busy">{move || session.annotation_loading_count.get().map(|count| format!("Drawing {count} annotations…")).unwrap_or_else(|| "Loading annotations…".into())}</span>
                </Show>
                <span class="readout">{move || {
                    let c = session.crosshair.get();
                    match session.voxel_shape.get() {
                        Some(s) => format!("crosshair {} {} {} of {}×{}×{}", c[0], c[1], c[2], s[0], s[1], s[2]),
                        None => String::new(),
                    }
                }}</span>
                <Show when=move || !session.hovered_labels.get().is_empty()>
                    <span class="readout">{move || {
                        let position = session.hovered_label_position.get().map(|(plane, xyz)| {
                            format!("{} ({}, {}, {}) · ", plane.label(), xyz[0], xyz[1], xyz[2])
                        }).unwrap_or_default();
                        format!("{position}{}", session.hovered_labels.get().into_iter().map(|(layer, value)| {
                        let region = value.acronym.or(value.name).map(|name| format!(" {name}")).unwrap_or_default();
                        format!("{layer}{region} · ID {}", value.id)
                    }).collect::<Vec<_>>().join(" | "))}}</span>
                </Show>
                <Show when=move || !is_2d()>
                    <span class="readout">{move || format!("3D zoom {:.2}", session.camera.get().zoom)}</span>
                </Show>
                <Show when=move || session.notice.get().is_some()>
                    <span class="error">{move || session.notice.get().unwrap_or_default()}</span>
                </Show>
                <Show when=move || session.error.get().is_some()>
                    <span class="error">{move || session.error.get().unwrap_or_default()}</span>
                </Show>
            </div>
        </div>
    }
}

#[allow(dead_code)]
#[component]
fn AnalysisDivider() -> impl IntoView {
    let session = expect_context::<Session>();
    let dragging = StoredValue::new(false);
    let update = move |ev: &web_sys::PointerEvent| {
        if !dragging.get_value() {
            return;
        }
        let Some(element) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        else {
            return;
        };
        let Some(parent) = element.parent_element() else {
            return;
        };
        let rect = parent.get_bounding_client_rect();
        let ratio = if session.pane_preset.get_untracked() == PanePreset::TwoDProfile {
            (ev.client_y() as f64 - rect.top()) / rect.height().max(1.0)
        } else {
            (ev.client_x() as f64 - rect.left()) / rect.width().max(1.0)
        };
        session.analysis_split_ratio.set(ratio.clamp(0.2, 0.8));
    };
    view! {
        <div class="analysis-divider"
            class:horizontal=move||session.pane_preset.get()==PanePreset::TwoDProfile
            style=move||format!("--divider-position:{}%",session.analysis_split_ratio.get()*100.0)
            on:pointerdown=move |ev| { dragging.set_value(true); if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) { let _ = target.set_pointer_capture(ev.pointer_id()); } }
            on:pointermove=move |ev| update(&ev)
            on:pointerup=move |_| { dragging.set_value(false); if let Ok(Some(storage)) = window().local_storage() { let _ = storage.set_item("rozt.analysisSplitRatio", &session.analysis_split_ratio.get_untracked().to_string()); } session.relayout(); }
            on:pointercancel=move |_| dragging.set_value(false)></div>
    }
}

#[allow(dead_code)]
#[component]
fn GridDivider(axis: usize) -> impl IntoView {
    let session = expect_context::<Session>();
    let dragging = StoredValue::new(false);
    let update = move |ev: &web_sys::PointerEvent| {
        if !dragging.get_value() {
            return;
        }
        let Some(element) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        else {
            return;
        };
        let Some(parent) = element.parent_element() else {
            return;
        };
        let rect = parent.get_bounding_client_rect();
        let ratio = if axis == 0 {
            (ev.client_x() as f64 - rect.left()) / rect.width().max(1.0)
        } else {
            (ev.client_y() as f64 - rect.top()) / rect.height().max(1.0)
        };
        session
            .grid_split_ratio
            .update(|ratios| ratios[axis] = ratio.clamp(0.2, 0.8));
    };
    view! {
        <div class="grid-divider" class:horizontal=axis==1
            style=move||format!("--divider-position:{}%",session.grid_split_ratio.get()[axis]*100.0)
            on:pointerdown=move |ev| { dragging.set_value(true); if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) { let _ = target.set_pointer_capture(ev.pointer_id()); } }
            on:pointermove=move |ev| update(&ev)
            on:pointerup=move |_| { dragging.set_value(false); if let Ok(Some(storage)) = window().local_storage() { let ratios=session.grid_split_ratio.get_untracked(); let _=storage.set_item("rozt.gridSplitX",&ratios[0].to_string()); let _=storage.set_item("rozt.gridSplitY",&ratios[1].to_string()); } session.relayout(); }
            on:pointercancel=move |_| dragging.set_value(false)></div>
    }
}

#[component]
fn ObjectContextMenuView() -> impl IntoView {
    let session = expect_context::<Session>();
    view! { <Show when=move||session.object_context_menu.get().is_some()>
        {move||session.object_context_menu.get().map(|menu|{let toggle_name=menu.object_name.clone();let inspect_name=menu.object_name.clone();let delete_name=menu.object_name.clone();let centroid=menu.centroid;let toggle_label=menu.label_only;let delete_label=menu.label_only;view!{
            <div class="object-context-menu" style:left=format!("{}px",menu.client[0]) style:top=format!("{}px",menu.client[1]) on:pointerleave=move|_|session.object_context_menu.set(None)>
                <div class="context-title">{format!("{} · ID {}",menu.object_name,menu.id)}</div>
                <button on:click=move|_|{let operation=if menu.toggled{ReviewOperation::Exclude}else{ReviewOperation::Include};if toggle_label {session.mutate_label_review(toggle_name.clone(),vec![menu.id],operation)} else {session.mutate_object_review(toggle_name.clone(),vec![menu.id],operation)};session.object_context_menu.set(None)}>{if menu.toggled{"Exclude"}else{"Include"}}</button>
                <button on:click=move|_|{session.centre_object(centroid);session.object_context_menu.set(None)}>"Centre in views"</button>
                <button disabled=menu.label_only on:click=move|_|{session.inspect_object_id(inspect_name.clone(),menu.id);session.object_context_menu.set(None)}>"Inspect measurements"</button>
                {(!menu.label_only&&session.tracking.get_untracked().iter().any(|set|set.detections==menu.object_name)).then(||{let include_name=menu.object_name.clone();let exclude_name=menu.object_name.clone();let select_name=menu.object_name.clone();view!{
                    <button on:click=move|_|{session.select_track_by_detection(select_name.clone(),menu.id);session.object_context_menu.set(None)}>"Select track"</button>
                    <button on:click=move|_|{session.review_whole_track(include_name.clone(),menu.id,ReviewOperation::Include);session.object_context_menu.set(None)}>"Include whole track"</button>
                    <button on:click=move|_|{session.review_whole_track(exclude_name.clone(),menu.id,ReviewOperation::Exclude);session.object_context_menu.set(None)}>"Exclude whole track"</button>
                }})}
                {menu.proof.clone().map(|proof|{
                    let selected=session.proofread.get_untracked().selected;
                    let readonly=session.readonly();
                    let can_split=session.label_layers.get_untracked().iter().find(|l|l.summary.name==proof.layer).is_some_and(|l|l.summary.has_region_graph||l.segment_map.as_ref().is_some_and(|m|m.region_graph));
                    let (p1,p2,p3,p4,p5)=(proof.clone(),proof.clone(),proof.clone(),proof.clone(),proof.clone());
                    view!{
                    <div class="context-title">{format!("Edit label · segment {}",proof.segment)}</div>
                    <button on:click=move|_|{session.proofread.update(|s|s.layer=Some(p1.layer.clone()));session.select_proof_segment(p1.layer.clone(),p1.segment);session.object_context_menu.set(None)}>"Select segment"</button>
                    <button on:click=move|_|{session.proofread.update(|s|s.layer=Some(p2.layer.clone()));session.isolate_proof_segment(p2.layer.clone(),p2.segment);session.object_context_menu.set(None)}>"Isolate segment"</button>
                    <button disabled=readonly||selected.is_none_or(|s|s==proof.segment) title=selected.map_or("Select a segment first".to_owned(),|s|format!("Merge segment {} into selected segment {s}",proof.segment))
                        on:click=move|_|{session.merge_with_selected(p3.layer.clone(),p3.segment);session.object_context_menu.set(None)}>"Merge with selected segment"</button>
                    <button disabled=readonly||!can_split title="Start splitting this segment with this point as a part A seed"
                        on:click=move|_|{session.start_split_at(p4.layer.clone(),p4.segment,p4.xyz);session.object_context_menu.set(None)}>"Split segment here…"</button>
                    <button disabled=readonly title="Move the fragment under the pointer into a new segment"
                        on:click=move|_|{session.proof_detach(p5.layer.clone(),p5.xyz);session.object_context_menu.set(None)}>"Detach this fragment"</button>
                }})}
                <button class="danger" on:click=move|_|{if delete_label {session.mutate_label_review(delete_name.clone(),vec![menu.id],ReviewOperation::Delete)} else {session.mutate_object_review(delete_name.clone(),vec![menu.id],ReviewOperation::Delete)};session.object_context_menu.set(None)}>"Delete object"</button>
            </div>
        }})}
    </Show> }
}

#[component]
fn SamAreaContextMenuView() -> impl IntoView {
    let session = expect_context::<Session>();
    view! { <Show when=move || session.sam_area_context_menu.get().is_some()>
        {move || session.sam_area_context_menu.get().map(|menu| {
            let activate_id = menu.id.clone();
            let delete_id = menu.id.clone();
            let point_index = menu.point_index;
            let active = session
                .sam_work_area
                .get_untracked()
                .is_some_and(|area| area.id == menu.id);
            view! {
                <div class="object-context-menu" style:left=format!("{}px", menu.client[0])
                    style:top=format!("{}px", menu.client[1])
                    on:pointerleave=move |_| session.sam_area_context_menu.set(None)>
                    <div class="context-title">{format!("SAM area · {}", menu.name)}</div>
                    <Show when=move || point_index.is_some()>
                        <button class="danger" on:click=move |_| {
                            if let Some(index) = point_index {
                                session.delete_sam_point(index);
                            }
                            session.sam_area_context_menu.set(None);
                        }>"Delete point"</button>
                    </Show>
                    <button disabled=active on:click=move |_| {
                        session.select_sam_work_area(Some(activate_id.clone()));
                        session.sam_area_context_menu.set(None);
                    }>{if active { "Active work area" } else { "Make active" }}</button>
                    <button class="danger" on:click=move |_| {
                        session.sam_area_context_menu.set(None);
                        session.delete_sam_work_area_by_id(delete_id.clone());
                    }>"Delete area"</button>
                </div>
            }
        })}
    </Show> }
}

fn profile_polyline(
    samples: &[ProfileSample],
    values: &[f32],
    width: f32,
    height: f32,
    pad: f32,
    y_min: f32,
    y_max: f32,
) -> String {
    let x_max = samples
        .last()
        .map(|sample| sample.distance.max(1.0))
        .unwrap_or(1.0);
    samples
        .iter()
        .zip(values)
        .filter(|(_, value)| value.is_finite())
        .map(|(sample, value)| {
            let x = pad + sample.distance / x_max * (width - 2.0 * pad);
            let y = height - pad - (*value - y_min) / (y_max - y_min) * (height - 2.0 * pad);
            format!("{x:.2},{y:.2}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn measurement_color(value: f64) -> [u8; 3] {
    measurement_lut_color(MeasurementLut::Viridis, value)
}

fn measurement_lut_stops(lut: MeasurementLut) -> &'static [[u8; 3]] {
    match lut {
        MeasurementLut::Viridis => &[
            [68, 1, 84],
            [59, 82, 139],
            [33, 145, 140],
            [94, 201, 98],
            [253, 231, 37],
        ],
        MeasurementLut::Cividis => &[
            [0, 34, 78],
            [78, 87, 108],
            [126, 124, 117],
            [180, 165, 100],
            [255, 233, 69],
        ],
        MeasurementLut::Magma => &[
            [0, 0, 4],
            [81, 18, 124],
            [183, 55, 121],
            [252, 137, 97],
            [252, 253, 191],
        ],
        MeasurementLut::BlueOrange => &[
            [0, 114, 178],
            [86, 180, 233],
            [238, 238, 238],
            [230, 159, 0],
            [213, 94, 0],
        ],
        MeasurementLut::Grayscale => &[[0, 0, 0], [255, 255, 255]],
    }
}

fn measurement_lut_color(lut: MeasurementLut, value: f64) -> [u8; 3] {
    let stops = measurement_lut_stops(lut);
    let scaled = value.clamp(0.0, 1.0) * (stops.len() - 1) as f64;
    let index = (scaled.floor() as usize).min(stops.len() - 2);
    let fraction = scaled - index as f64;
    std::array::from_fn(|axis| {
        (f64::from(stops[index][axis]) * (1.0 - fraction)
            + f64::from(stops[index + 1][axis]) * fraction)
            .round() as u8
    })
}

fn measurement_lut_gradient(lut: MeasurementLut) -> String {
    let stops = measurement_lut_stops(lut);
    let colors = stops
        .iter()
        .enumerate()
        .map(|(index, [r, g, b])| {
            let position = index as f64 * 100.0 / (stops.len() - 1) as f64;
            format!("rgb({r},{g},{b}) {position:.1}%")
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("linear-gradient(90deg,{colors})")
}

fn format_gate_axis_value(value: f64, span: f64) -> String {
    let magnitude = value.abs().max(span.abs());
    if magnitude != 0.0 && !(1.0e-3..1.0e5).contains(&magnitude) {
        format!("{value:.2e}")
    } else if span.abs() < 0.01 {
        format!("{value:.4}")
    } else if span.abs() < 10.0 {
        format!("{value:.2}")
    } else {
        format!("{value:.0}")
    }
}

fn profile_length_label(response: &LineProfileResponse) -> String {
    let pixels = format!("{:.1} px", response.pixel_length);
    let Some(length) = response.physical_length else {
        return pixels;
    };
    let unit = match response.physical_unit.as_deref().unwrap_or("") {
        "micrometer" | "micrometre" | "um" | "µm" => "µm",
        other => other,
    };
    if unit.is_empty() {
        pixels
    } else {
        format!("{pixels} · {length:.2} {unit}")
    }
}

#[component]
fn LineProfilePanel() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move || session.line_profile.get().is_some()>
            {move || {
                let Some(profile) = session.line_profile.get() else {
                    return view! { <span></span> }.into_any();
                };
                let channel_views = session.layers.get().first().map(|layer| layer.channels.clone())
                    .unwrap_or_default();
                let legend = channel_views.iter().filter(|channel| channel.enabled).map(|channel| {
                    let color = color_hex(channel.color_srgb);
                    let name = channel.label.clone().filter(|label| !label.trim().is_empty())
                        .unwrap_or_else(|| format!("Channel {}", channel.source_index + 1));
                    view! {
                        <span class="profile-channel">
                            <span class="profile-swatch" style:background=color></span>
                            {name}
                        </span>
                    }
                }).collect_view();
                let body = if profile.loading {
                    view! { <div class="profile-empty">"Sampling…"</div> }.into_any()
                } else if let Some(error) = profile.error {
                    view! { <div class="profile-error">{error}</div> }.into_any()
                } else if let Some(mut response) = profile.response {
                    let normalized = session.profile_normalize.get();
                    if normalized {
                        normalize_profile_channels(&mut response.channels);
                    }
                    let mut y_min = f32::INFINITY;
                    let mut y_max = f32::NEG_INFINITY;
                    for channel in &response.channels {
                        for value in &channel.values {
                            if value.is_finite() {
                                y_min = y_min.min(*value);
                                y_max = y_max.max(*value);
                            }
                        }
                    }
                    if !y_min.is_finite() || !y_max.is_finite() {
                        view! { <div class="profile-empty">"No finite values on this line."</div> }.into_any()
                    } else {
                        if (y_max - y_min).abs() < f32::EPSILON {
                            y_max = y_min + 1.0;
                        }
                        let width = 640.0_f32;
                        let height = 140.0_f32;
                        let pad = 10.0_f32;
                        let length_label = profile_length_label(&response);
                        let lines = response.channels.iter().filter_map(|channel| {
                            let view = channel_views.iter().find(|view| view.source_index == channel.index)?;
                            let points = profile_polyline(
                                &response.samples, &channel.values, width, height, pad, y_min, y_max,
                            );
                            (!points.is_empty()).then(|| view! {
                                <polyline class="profile-line" points=points stroke=color_hex(view.color_srgb)/>
                            })
                        }).collect_view();
                        view! {
                            <div class="profile-plot">
                                <svg viewBox=format!("0 0 {width} {height}") preserveAspectRatio="none">
                                    <line class="profile-axis" x1=pad y1=height-pad x2=width-pad y2=height-pad/>
                                    <line class="profile-axis" x1=pad y1=pad x2=pad y2=height-pad/>
                                    {lines}
                                </svg>
                                <div class="profile-range">
                                    <span>{format!("{y_min:.3}")}</span>
                                    <span>{format!("{length_label} · level {}", response.level)}</span>
                                    <span>{format!("{y_max:.3}")}</span>
                                </div>
                            </div>
                        }.into_any()
                    }
                } else {
                    view! { <div class="profile-empty">"Draw a line in XY."</div> }.into_any()
                };
                view! {
                    <section class="profile-panel">
                        <header class="profile-header">
                            <div>
                                <h3>"Line profile"</h3>
                                <div class="profile-channels">{legend}</div>
                            </div>
                            <div class="profile-actions">
                                <button class="profile-normalize" class:active=move || session.profile_normalize.get()
                                    aria-pressed=move || session.profile_normalize.get().to_string()
                                    title="Scale each channel by its own largest profile intensity"
                                    on:click=move |_| session.profile_normalize.update(|value| *value = !*value)>
                                    "Normalize"
                                </button>
                                <button class="profile-close" title="Close profile" on:click=move |_| session.close_line_profile()>"×"</button>
                            </div>
                        </header>
                        {body}
                    </section>
                }.into_any()
            }}
        </Show>
    }
}

/// One slice pane as a 2-D camera: the slice image is placed so the session's focus sits at
/// the pane's centre at the pane's zoom; drag pans (moving the focus, hence the other panes'
/// cuts). Wheel zoom defaults to that shared centre and can optionally anchor at the pointer.
/// The crosshair is implicit — the centre — and not drawn.
fn annotation_geometry(tool: AnnotationTool, points: &[[f64; 2]]) -> Option<(Geometry, bool)> {
    let first = *points.first()?;
    let last = *points.last()?;
    match tool {
        AnnotationTool::Point => Some((Geometry::Point(first), false)),
        AnnotationTool::Rectangle => {
            Some((Geometry::rect(first[0], first[1], last[0], last[1]), false))
        }
        AnnotationTool::Ellipse => {
            let (cx, cy) = ((first[0] + last[0]) * 0.5, (first[1] + last[1]) * 0.5);
            let (rx, ry) = (
                (first[0] - last[0]).abs() * 0.5,
                (first[1] - last[1]).abs() * 0.5,
            );
            if rx < 0.01 || ry < 0.01 {
                return None;
            }
            let mut ring = (0..48)
                .map(|step| {
                    let a = std::f64::consts::TAU * step as f64 / 48.0;
                    [cx + rx * a.cos(), cy + ry * a.sin()]
                })
                .collect::<Vec<_>>();
            ring.push(ring[0]);
            Some((Geometry::Polygon(vec![ring]), true))
        }
        AnnotationTool::Polygon | AnnotationTool::FreehandRegion => {
            let mut ring = simplify_annotation_points(points);
            if ring.len() < 3 {
                return None;
            }
            if ring.first() != ring.last() {
                ring.push(ring[0]);
            }
            Some((Geometry::Polygon(vec![ring]), false))
        }
        AnnotationTool::Polyline | AnnotationTool::FreehandLine => {
            let path = simplify_annotation_points(points);
            (path.len() >= 2).then_some((Geometry::LineString(path), false))
        }
        AnnotationTool::Pan
        | AnnotationTool::Select
        | AnnotationTool::Profile
        | AnnotationTool::SamArea
        | AnnotationTool::SamPositive
        | AnnotationTool::SamNegative
        | AnnotationTool::SamBox
        | AnnotationTool::SamPolygon
        | AnnotationTool::SamBrushAdd
        | AnnotationTool::SamBrushSubtract
        | AnnotationTool::SamBrushErase
        | AnnotationTool::SamCorrectionAdd
        | AnnotationTool::SamCorrectionRemove
        | AnnotationTool::SamCorrectionPick => None,
    }
}

fn simplify_annotation_points(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    for point in points {
        if out
            .last()
            .is_none_or(|last: &[f64; 2]| (point[0] - last[0]).hypot(point[1] - last[1]) >= 0.5)
        {
            out.push(*point);
        }
    }
    out
}

fn annotation_svg_path(geometry: &Geometry, point_radius: f64) -> String {
    let mut result = String::new();
    for point in geometry.markers() {
        let (x, y, r) = (point[0], point[1], point_radius);
        result.push_str(&format!(
            "M {} {} a {r} {r} 0 1 0 {} 0 a {r} {r} 0 1 0 {} 0 ",
            x - r,
            y,
            2.0 * r,
            -2.0 * r
        ));
    }
    for path in geometry.outlines() {
        for (index, point) in path.iter().enumerate() {
            result.push_str(&format!(
                "{} {} {} ",
                if index == 0 { "M" } else { "L" },
                point[0],
                point[1]
            ));
        }
    }
    result
}

fn annotation_z_fade(item: &Annotation, z: i32, slab: f64) -> f64 {
    let end = item.plane.z as i64 + item.z_extent as i64;
    let distance = if (z as i64) < item.plane.z as i64 {
        item.plane.z as i64 - z as i64
    } else if z as i64 > end {
        z as i64 - end
    } else {
        0
    };
    if slab > 0.0 {
        (1.0 - distance as f64 / slab).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[derive(Clone)]
enum AnnotationHandle {
    Body,
    Vertex(usize, usize),
    Corner([f64; 2]),
}

#[derive(Clone)]
struct AnnotationDrag {
    original: Annotation,
    start: [f64; 2],
    handle: AnnotationHandle,
}

#[derive(Clone, Copy)]
struct ClickPanGesture {
    tool: AnnotationTool,
    at: [f64; 2],
    client: [i32; 2],
    /// Capture the modifier at pointer-down; browsers do not guarantee that it is still present
    /// on pointer-up, and users commonly release Shift while completing the click.
    additive: bool,
    /// Annotation selected by a click in Select mode. Committed only on pointer-up after the
    /// gesture has remained below the pan threshold.
    annotation: Option<u64>,
}

fn selected_handle(annotation: &Annotation, at: [f64; 2], pad: f64) -> AnnotationHandle {
    if annotation.is_ellipse || is_rectangle_annotation(annotation) {
        if let Some([x0, y0, x1, y1]) = annotation.bounds() {
            for (corner, opposite) in [
                ([x0, y0], [x1, y1]),
                ([x1, y0], [x0, y1]),
                ([x1, y1], [x0, y0]),
                ([x0, y1], [x1, y0]),
            ] {
                if (corner[0] - at[0]).hypot(corner[1] - at[1]) <= pad {
                    return AnnotationHandle::Corner(opposite);
                }
            }
        }
    } else {
        for (path_index, path) in annotation.geometry.outlines().iter().enumerate() {
            for (vertex_index, point) in path.iter().enumerate() {
                if (point[0] - at[0]).hypot(point[1] - at[1]) <= pad {
                    return AnnotationHandle::Vertex(path_index, vertex_index);
                }
            }
        }
    }
    AnnotationHandle::Body
}

fn closest_annotation_edge(
    annotation: &Annotation,
    at: [f64; 2],
    pad: f64,
) -> Option<(usize, usize)> {
    let mut closest = None;
    let mut best = pad * pad;
    for (path_index, path) in annotation.geometry.outlines().iter().enumerate() {
        for (edge_index, pair) in path.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let length = dx * dx + dy * dy;
            if length <= 0.0 {
                continue;
            }
            let t = (((at[0] - a[0]) * dx + (at[1] - a[1]) * dy) / length).clamp(0.0, 1.0);
            let distance = (at[0] - a[0] - t * dx).powi(2) + (at[1] - a[1] - t * dy).powi(2);
            if distance < best {
                best = distance;
                closest = Some((path_index, edge_index));
            }
        }
    }
    closest
}

fn is_rectangle_annotation(annotation: &Annotation) -> bool {
    match &annotation.geometry {
        Geometry::Polygon(rings) if rings.len() == 1 && rings[0].len() == 5 => {
            let p = &rings[0];
            p[0] == p[4]
                && p[0][1] == p[1][1]
                && p[1][0] == p[2][0]
                && p[2][1] == p[3][1]
                && p[3][0] == p[0][0]
        }
        _ => false,
    }
}

fn move_annotation_drag(drag: &AnnotationDrag, at: [f64; 2]) -> Annotation {
    let mut next = drag.original.clone();
    let dx = at[0] - drag.start[0];
    let dy = at[1] - drag.start[1];
    match drag.handle {
        AnnotationHandle::Body => next.geometry.translate(dx, dy),
        AnnotationHandle::Vertex(path, vertex) => {
            next.geometry.move_vertex(path, vertex, dx, dy);
        }
        AnnotationHandle::Corner(opposite) => {
            let sx = if (drag.start[0] - opposite[0]).abs() > 1e-6 {
                (at[0] - opposite[0]) / (drag.start[0] - opposite[0])
            } else {
                1.0
            };
            let sy = if (drag.start[1] - opposite[1]).abs() > 1e-6 {
                (at[1] - opposite[1]) / (drag.start[1] - opposite[1])
            } else {
                1.0
            };
            next.geometry
                .scale_about(opposite[0], opposite[1], sx.max(0.01), sy.max(0.01));
        }
    }
    next
}

#[component]
fn OrthoPane(plane: Plane) -> impl IntoView {
    let session = expect_context::<Session>();
    let (h_axis, v_axis, _) = plane.axes();
    let pane_index = plane.index();
    let node_ref = *session.ortho_panes.get(plane);
    let object_canvas = NodeRef::<leptos::html::Canvas>::new();
    let sam_preview_canvas = NodeRef::<leptos::html::Canvas>::new();
    let hidden = move || !session.view_mode.get().shows_plane(plane);
    let image = move || {
        session
            .slices
            .get()
            .map(|slices| slices.images.get(plane).clone())
    };
    let is_viewport = move || session.slices.get().is_some_and(|slices| slices.viewport);
    // The pane size and independent pixels-per-voxel scales at zoom 1. Using the NGFF spacing
    // here keeps anisotropic side views physically registered instead of treating Z as square.
    let geometry = move || -> Option<(f64, f64, [f64; 2])> {
        let _ = session.layout_tick.get();
        let pane = node_ref.get()?;
        let rect = pane.get_bounding_client_rect();
        let shape = session.voxel_shape.get()?;
        let spacing = session.voxel_spacing.get();
        let dims = (
            shape[h_axis].max(1) as f64 * spacing[h_axis].max(f64::EPSILON),
            shape[v_axis].max(1) as f64 * spacing[v_axis].max(f64::EPSILON),
        );
        let fit = (rect.width() / dims.0).min(rect.height() / dims.1);
        (fit.is_finite() && fit > 0.0).then_some((
            rect.width(),
            rect.height(),
            [fit * spacing[h_axis], fit * spacing[v_axis]],
        ))
    };
    let placement = move || -> Option<(f64, f64, f64, f64)> {
        let (width, height, base_scale) = geometry()?;
        let shape = session.voxel_shape.get()?;
        let zoom = *session.zoom_2d.get().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let focus = session.focus.get();
        Some((
            width * 0.5 - focus[h_axis] * scale[0],
            height * 0.5 - focus[v_axis] * scale[1],
            shape[h_axis] as f64 * scale[0],
            shape[v_axis] as f64 * scale[1],
        ))
    };
    let scale_bar = move || {
        let (_, _, base_scale) = geometry()?;
        let pixels_per_voxel = base_scale[0] * *session.zoom_2d.get().get(plane);
        let spacing = session.voxel_spacing.get()[h_axis];
        let units = session.spatial_units.get();
        scale_bar_spec(pixels_per_voxel, spacing, units[h_axis].as_deref())
    };
    // Crosshair motion in either of the other panes changes this pane's semantic slice. Starting
    // an HTTP image request for every pointer event floods the browser and server with work that
    // cannot commit. Placement still follows `focus` immediately; only source cut selection is
    // coalesced to the last value after a short quiet period.
    let render_cut = RwSignal::new(session.crosshair.get_untracked()[plane.axes().2]);
    let render_cut_revision = StoredValue::new(0_u64);
    Effect::new(move |_| {
        let wanted = session.crosshair.get()[plane.axes().2];
        if wanted == render_cut.get_untracked() {
            return;
        }
        let revision = render_cut_revision.get_value().wrapping_add(1);
        render_cut_revision.set_value(revision);
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(75).await;
            if render_cut_revision.get_value() == revision {
                render_cut.set(wanted);
            }
        });
    });
    let plane_position = move || {
        let axis = plane.axes().2;
        let index = render_cut.get();
        let physical = (f64::from(index) + 0.5) * session.voxel_spacing.get()[axis];
        let units = session.spatial_units.get();
        let unit = match units[axis].as_deref().unwrap_or("") {
            "micrometer" | "micrometre" | "um" | "µm" => "µm",
            other => other,
        };
        let axis_name = ["X", "Y", "Z"][axis];
        if unit.is_empty() {
            format!("{axis_name} {index}")
        } else {
            format!("{axis_name} {index} · {physical:.3} {unit}")
        }
    };
    // A completed viewport remains a correctly registered fallback while focus and zoom move.
    // Reproject it immediately; source-aligned tiles below progressively replace it.
    let cached_view_placement = move || -> Option<(f64, f64, f64, f64)> {
        let slices = session.slices.get()?;
        let capture = slices.capture;
        let cut_axis = plane.axes().2;
        if capture.crosshair_xyz[cut_axis] != session.crosshair.get()[cut_axis]
            || capture.timepoint != session.timepoint.get()
            || capture.tile_generation != session.tile_generation.get()
        {
            return None;
        }
        let (width, height, base_scale) = geometry()?;
        let shape = session.voxel_shape.get()?;
        let spacing = session.voxel_spacing.get();
        let old_fit = (capture.pane_size[0] as f64
            / (shape[h_axis].max(1) as f64 * spacing[h_axis].max(f64::EPSILON)))
        .min(
            capture.pane_size[1] as f64
                / (shape[v_axis].max(1) as f64 * spacing[v_axis].max(f64::EPSILON)),
        );
        let old_scale = [
            old_fit * spacing[h_axis] * capture.zooms[pane_index],
            old_fit * spacing[v_axis] * capture.zooms[pane_index],
        ];
        if old_scale
            .iter()
            .any(|scale| !scale.is_finite() || *scale <= 0.0)
        {
            return None;
        }
        let zoom = *session.zoom_2d.get().get(plane);
        let current_scale = base_scale.map(|value| value * zoom);
        let current_focus = session.focus.get();
        let world_width = capture.pane_size[0] as f64 / old_scale[0];
        let world_height = capture.pane_size[1] as f64 / old_scale[1];
        let drawn_width = world_width * current_scale[0];
        let drawn_height = world_height * current_scale[1];
        Some((
            width * 0.5 + (capture.focus_xyz[h_axis] - current_focus[h_axis]) * current_scale[0]
                - drawn_width * 0.5,
            height * 0.5 + (capture.focus_xyz[v_axis] - current_focus[v_axis]) * current_scale[1]
                - drawn_height * 0.5,
            drawn_width,
            drawn_height,
        ))
    };
    let visible_tiles = move || -> Option<SliceTileSet> {
        if !session.any_image_visible() {
            return None;
        }
        let shape0 = session.voxel_shape.get()?;
        let levels = session.pyramid_shapes_xyz.get();
        if levels.is_empty() {
            return None;
        }
        let dataset = session.dataset.get()?;
        let pane = node_ref.get()?;
        let [physical_width, physical_height] = {
            let (width, height) = physical_size(&pane);
            [width, height]
        };
        let (width, height, base_scale) = geometry()?;
        let zoom = *session.zoom_2d.get().get(plane);
        let level = plane_tile_level(
            plane,
            shape0,
            &levels,
            [physical_width, physical_height],
            zoom,
            session.voxel_spacing.get(),
        );
        let level_shape = levels[level];
        let scale = base_scale.map(|value| value * zoom);
        let focus = session.focus.get();
        let world_bounds = [
            (focus[h_axis] - width * 0.5 / scale[0]).max(0.0),
            (focus[v_axis] - height * 0.5 / scale[1]).max(0.0),
            (focus[h_axis] + width * 0.5 / scale[0]).min(shape0[h_axis] as f64),
            (focus[v_axis] + height * 0.5 / scale[1]).min(shape0[v_axis] as f64),
        ];
        if world_bounds[2] <= world_bounds[0] || world_bounds[3] <= world_bounds[1] {
            return None;
        }
        let tile_edge = adaptive_plane_tile_edge([
            base_scale[0] * zoom * shape0[h_axis] as f64 / level_shape[h_axis].max(1) as f64
                * physical_width as f64
                / width.max(1.0),
            base_scale[1] * zoom * shape0[v_axis] as f64 / level_shape[v_axis].max(1) as f64
                * physical_height as f64
                / height.max(1.0),
        ]);
        let source_bounds = [
            (world_bounds[0] * level_shape[h_axis] as f64 / shape0[h_axis] as f64).floor() as u32,
            (world_bounds[1] * level_shape[v_axis] as f64 / shape0[v_axis] as f64).floor() as u32,
            (world_bounds[2] * level_shape[h_axis] as f64 / shape0[h_axis] as f64).ceil() as u32,
            (world_bounds[3] * level_shape[v_axis] as f64 / shape0[v_axis] as f64).ceil() as u32,
        ];
        let tile_min = [source_bounds[0] / tile_edge, source_bounds[1] / tile_edge];
        let tile_max = [
            source_bounds[2].saturating_sub(1) / tile_edge,
            source_bounds[3].saturating_sub(1) / tile_edge,
        ];
        let origin = session.origin.get();
        let source_revision = session.source_revision.get();
        if source_revision.is_empty() {
            return None;
        }
        let layers = session.layers.get();
        let slice_windows = session.slice_windows.get();
        let recipe = TileDisplayRecipe::from_layers(&layers, &slice_windows);
        let mut tiles = Vec::new();
        for tile_y in tile_min[1]..=tile_max[1] {
            for tile_x in tile_min[0]..=tile_max[0] {
                let source_x = tile_x * tile_edge;
                let source_y = tile_y * tile_edge;
                let source_width = tile_edge.min(level_shape[h_axis].saturating_sub(source_x));
                let source_height = tile_edge.min(level_shape[v_axis].saturating_sub(source_y));
                tiles.push(SliceTilePlacement {
                    src: plane_tile_url(
                        &origin,
                        &dataset,
                        plane,
                        level as u32,
                        render_cut.get(),
                        tile_x,
                        tile_y,
                        tile_edge,
                        session.timepoint.get(),
                        &source_revision,
                        &recipe,
                    ),
                    source_x,
                    source_y,
                    source_width,
                    source_height,
                });
            }
        }
        Some(SliceTileSet {
            content_key: TileContentKey {
                dataset,
                source: format!("image:{source_revision}"),
                plane,
                cut: render_cut.get(),
                timepoint: session.timepoint.get(),
                render_generation: session.tile_generation.get(),
            },
            level,
            tiles,
        })
    };
    // Tile images keep source-level coordinates. One reactive parent transform moves them during
    // pan/zoom, so keyed tile nodes survive while their URL is valid. At a pyramid transition the
    // level in the URL changes and <For> removes the old bitmap instead of stretching it into the
    // new tile's position while the replacement image decodes.
    let tile_layer_transform = move |level: usize| -> String {
        let Some(shape0) = session.voxel_shape.get() else {
            return String::new();
        };
        let levels = session.pyramid_shapes_xyz.get();
        let Some((width, height, base_scale)) = geometry() else {
            return String::new();
        };
        let zoom = *session.zoom_2d.get().get(plane);
        let Some(level_shape) = levels.get(level).copied() else {
            return String::new();
        };
        let focus = session.focus.get();
        let scale = base_scale.map(|value| value * zoom);
        let scale_x = scale[0] * shape0[h_axis] as f64 / level_shape[h_axis].max(1) as f64;
        let scale_y = scale[1] * shape0[v_axis] as f64 / level_shape[v_axis].max(1) as f64;
        let translate_x = width * 0.5 - focus[h_axis] * scale[0];
        let translate_y = height * 0.5 - focus[v_axis] * scale[1];
        format!("matrix({scale_x},0,0,{scale_y},{translate_x},{translate_y})")
    };
    let label_tile_sets = move || -> Vec<LabelTileSet> {
        let Some(base_shape) = session.voxel_shape.get() else {
            return Vec::new();
        };
        let Some((width, height, base_scale)) = geometry() else {
            return Vec::new();
        };
        let Some(dataset) = session.dataset.get() else {
            return Vec::new();
        };
        let zoom = *session.zoom_2d.get().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let focus = session.focus.get();
        let bounds = [
            (focus[h_axis] - width * 0.5 / scale[0]).max(0.0),
            (focus[v_axis] - height * 0.5 / scale[1]).max(0.0),
            (focus[h_axis] + width * 0.5 / scale[0]).min(base_shape[h_axis] as f64),
            (focus[v_axis] + height * 0.5 / scale[1]).min(base_shape[v_axis] as f64),
        ];
        let origin = session.origin.get();
        let generation = session.feature_generation.get();
        let cut = render_cut.get();
        let mut sets = session
            .label_layers
            .get()
            .into_iter()
            .filter(|layer| layer.visible)
            .flat_map(|layer| {
                if layer.isolate {
                    layer.selection_variants()
                } else {
                    vec![layer]
                }
            })
            .filter_map(|layer| {
                let pane: web_sys::Element = node_ref.get()?.into();
                let physical = physical_size(&pane);
                if !label_supports_plane(layer.summary.shape_xyz, plane) {
                    return None;
                }
                let level = plane_tile_level(
                    plane,
                    layer.summary.shape_xyz,
                    &layer.summary.levels,
                    [physical.0, physical.1],
                    zoom,
                    session.voxel_spacing.get(),
                );
                let level_shape = *layer.summary.levels.get(level)?;
                let source = [
                    (bounds[0] * level_shape[h_axis] as f64 / base_shape[h_axis].max(1) as f64)
                        .floor() as u32,
                    (bounds[1] * level_shape[v_axis] as f64 / base_shape[v_axis].max(1) as f64)
                        .floor() as u32,
                    (bounds[2] * level_shape[h_axis] as f64 / base_shape[h_axis].max(1) as f64)
                        .ceil()
                        .min(level_shape[h_axis] as f64) as u32,
                    (bounds[3] * level_shape[v_axis] as f64 / base_shape[v_axis].max(1) as f64)
                        .ceil()
                        .min(level_shape[v_axis] as f64) as u32,
                ];
                if source[2] <= source[0] || source[3] <= source[1] {
                    return None;
                }
                const TILE: u32 = 512;
                let min = [source[0] / TILE, source[1] / TILE];
                let max = [
                    source[2].saturating_sub(1) / TILE,
                    source[3].saturating_sub(1) / TILE,
                ];
                let selected = layer
                    .isolate
                    .then_some(layer.selected.as_ref().map(|v| v.id).unwrap_or(0));
                let selected_entity = layer
                    .isolate
                    .then(|| {
                        layer
                            .selected
                            .as_ref()
                            .and_then(|v| v.display_entity.as_ref())
                    })
                    .flatten();
                let measurement = label_tile_measurement_style(session, &layer);
                let review = label_tile_review_style(session, &layer);
                let color_key = layer
                    .color_domain
                    .as_ref()
                    .map_or("display", ngff_label_map::DomainId::as_str);
                let selection_key = selected.map_or_else(|| "all".to_owned(), |id| id.to_string());
                let mut tiles = Vec::new();
                for ty in min[1]..=max[1] {
                    for tx in min[0]..=max[0] {
                        let sx = tx * TILE;
                        let sy = ty * TILE;
                        tiles.push(SliceTilePlacement {
                            src: label_plane_tile_url(
                                &origin,
                                &dataset,
                                &layer.summary.name,
                                plane,
                                level as u32,
                                tx,
                                ty,
                                generation,
                                layer.outline,
                                selected,
                                selected_entity,
                                1.0,
                                cut,
                                session.timepoint.get(),
                                measurement
                                    .as_ref()
                                    .map(|(name, column, range)| (name.as_str(), *column, *range)),
                                review.as_ref().map(|style| {
                                    (
                                        style.objects.as_str(),
                                        style.toggled_only,
                                        style.revision,
                                        style.gate.as_ref(),
                                        style.highlight_gate.as_ref(),
                                    )
                                }),
                                Session::segment_map_revision(&layer),
                                layer.color_domain.as_ref(),
                                Session::identity_generation(&layer),
                                session.shows_fragments(&layer.summary.name),
                            ),
                            source_x: sx,
                            source_y: sy,
                            source_width: TILE.min(level_shape[h_axis] - sx),
                            source_height: TILE.min(level_shape[v_axis] - sy),
                        })
                    }
                }
                Some(LabelTileSet {
                    name: layer.summary.name.clone(),
                    key: format!(
                        "{}:{}:{color_key}:{selection_key}:{cut}:{level}:{generation}",
                        layer.summary.name,
                        plane.route_token()
                    ),
                    content_key: TileContentKey {
                        dataset: dataset.clone(),
                        source: format!("label:{}:{selection_key}", layer.summary.name),
                        plane,
                        cut,
                        timepoint: session.timepoint.get(),
                        render_generation: generation,
                    },
                    level,
                    level_shape,
                    tiles,
                })
            })
            .collect::<Vec<_>>();
        if let Some(preview) = session.job_label_preview.get().filter(|preview| {
            preview.input_dataset == dataset && label_supports_plane(preview.shape_xyz, plane)
        }) {
            if let Some(pane) = node_ref
                .get()
                .map(|element| Into::<web_sys::Element>::into(element))
            {
                let physical = physical_size(&pane);
                let level = plane_tile_level(
                    plane,
                    preview.shape_xyz,
                    &preview.levels,
                    [physical.0, physical.1],
                    zoom,
                    session.voxel_spacing.get(),
                );
                if let Some(level_shape) = preview.levels.get(level).copied() {
                    let source = [
                        (bounds[0] * level_shape[h_axis] as f64 / base_shape[h_axis].max(1) as f64)
                            .floor() as u32,
                        (bounds[1] * level_shape[v_axis] as f64 / base_shape[v_axis].max(1) as f64)
                            .floor() as u32,
                        (bounds[2] * level_shape[h_axis] as f64 / base_shape[h_axis].max(1) as f64)
                            .ceil()
                            .min(level_shape[h_axis] as f64) as u32,
                        (bounds[3] * level_shape[v_axis] as f64 / base_shape[v_axis].max(1) as f64)
                            .ceil()
                            .min(level_shape[v_axis] as f64) as u32,
                    ];
                    if source[2] > source[0] && source[3] > source[1] {
                        const TILE: u32 = 512;
                        let min = [source[0] / TILE, source[1] / TILE];
                        let max = [
                            source[2].saturating_sub(1) / TILE,
                            source[3].saturating_sub(1) / TILE,
                        ];
                        let tile_count =
                            (max[0] - min[0] + 1) as u64 * (max[1] - min[1] + 1) as u64;
                        if tile_count > 64 {
                            return sets;
                        }
                        let mut tiles = Vec::new();
                        for ty in min[1]..=max[1] {
                            for tx in min[0]..=max[0] {
                                let sx = tx * TILE;
                                let sy = ty * TILE;
                                tiles.push(SliceTilePlacement {
                                    src: job_label_preview_plane_tile_url(
                                        &origin,
                                        &preview.job_id,
                                        plane,
                                        level as u32,
                                        cut,
                                        tx,
                                        ty,
                                        session.tile_generation.get(),
                                    ),
                                    source_x: sx,
                                    source_y: sy,
                                    source_width: TILE.min(level_shape[h_axis] - sx),
                                    source_height: TILE.min(level_shape[v_axis] - sy),
                                });
                            }
                        }
                        sets.push(LabelTileSet {
                            name: format!("@job-preview:{}", preview.job_id),
                            key: format!(
                                "@job-preview:{}:{}:{cut}:{level}:{generation}",
                                preview.job_id,
                                plane.route_token()
                            ),
                            content_key: TileContentKey {
                                dataset: dataset.clone(),
                                source: format!("job-preview:{}", preview.job_id),
                                plane,
                                cut,
                                timepoint: session.timepoint.get(),
                                render_generation: session.tile_generation.get(),
                            },
                            level,
                            level_shape,
                            tiles,
                        });
                    }
                }
            }
        }
        sets
    };
    // Selection and hover feedback are separate transparent overlays, so changing an ID never
    // replaces or blanks the committed label tiles. Selection covers the viewport and persists;
    // hover remains limited to nearby tiles to avoid re-rendering the viewport on every move.
    let hover_label_tile_sets = move || -> Vec<LabelTileSet> {
        let hovered_position = session
            .hovered_label_position
            .get()
            .filter(|(hover_plane, _)| *hover_plane == plane)
            .map(|(_, xyz)| xyz);
        let Some(base_shape) = session.voxel_shape.get() else {
            return Vec::new();
        };
        let Some((width, height, base_scale)) = geometry() else {
            return Vec::new();
        };
        let Some(dataset) = session.dataset.get() else {
            return Vec::new();
        };
        let pane: web_sys::Element = match node_ref.get() {
            Some(pane) => pane.into(),
            None => return Vec::new(),
        };
        let physical = physical_size(&pane);
        let zoom = *session.zoom_2d.get().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let focus = session.focus.get();
        let bounds = [
            (focus[h_axis] - width * 0.5 / scale[0]).max(0.0),
            (focus[v_axis] - height * 0.5 / scale[1]).max(0.0),
            (focus[h_axis] + width * 0.5 / scale[0]).min(base_shape[h_axis] as f64),
            (focus[v_axis] + height * 0.5 / scale[1]).min(base_shape[v_axis] as f64),
        ];
        let hovered = session.hovered_labels.get();
        let origin = session.origin.get();
        let generation = session.feature_generation.get();
        let cut = render_cut.get();
        session
            .label_layers
            .get()
            .into_iter()
            .filter(|layer| layer.visible && label_supports_plane(layer.summary.shape_xyz, plane))
            .flat_map(|layer| {
                let variants = layer.selection_variants();
                if variants.is_empty() {
                    vec![layer]
                } else {
                    variants
                }
            })
            .filter_map(|layer| {
                let selected_id = layer
                    .selected
                    .as_ref()
                    .map(|selected| selected.id)
                    .filter(|id| *id != 0);
                let hovered_id = layer
                    .hover_outline
                    .then(|| {
                        hovered
                            .iter()
                            .find(|(name, _)| name == &layer.summary.name)
                            .map(|(_, value)| value.id)
                    })
                    .flatten()
                    .filter(|id| *id != 0);
                let selected_highlight = selected_id.is_some();
                let id = selected_id.or(hovered_id)?;
                if id == 0
                    || (layer.isolate
                        && layer
                            .selected
                            .as_ref()
                            .is_none_or(|selected| selected.id != id))
                {
                    return None;
                }
                let level = plane_tile_level(
                    plane,
                    layer.summary.shape_xyz,
                    &layer.summary.levels,
                    [physical.0, physical.1],
                    zoom,
                    session.voxel_spacing.get(),
                );
                let level_shape = *layer.summary.levels.get(level)?;
                const TILE: u32 = 512;
                let source = [
                    (bounds[0] * level_shape[h_axis] as f64 / base_shape[h_axis].max(1) as f64)
                        .floor() as u32,
                    (bounds[1] * level_shape[v_axis] as f64 / base_shape[v_axis].max(1) as f64)
                        .floor() as u32,
                    (bounds[2] * level_shape[h_axis] as f64 / base_shape[h_axis].max(1) as f64)
                        .ceil()
                        .min(level_shape[h_axis] as f64) as u32,
                    (bounds[3] * level_shape[v_axis] as f64 / base_shape[v_axis].max(1) as f64)
                        .ceil()
                        .min(level_shape[v_axis] as f64) as u32,
                ];
                if source[2] <= source[0] || source[3] <= source[1] {
                    return None;
                }
                let visible_min = [source[0] / TILE, source[1] / TILE];
                let visible_max = [
                    source[2].saturating_sub(1) / TILE,
                    source[3].saturating_sub(1) / TILE,
                ];
                let (min, max, position_key) = if selected_highlight {
                    (visible_min, visible_max, "viewport".to_owned())
                } else {
                    let xyz = hovered_position?;
                    let level_u = ((u64::from(xyz[h_axis]) * u64::from(level_shape[h_axis]))
                        / u64::from(base_shape[h_axis].max(1)))
                    .min(u64::from(level_shape[h_axis].saturating_sub(1)))
                        as u32;
                    let level_v = ((u64::from(xyz[v_axis]) * u64::from(level_shape[v_axis]))
                        / u64::from(base_shape[v_axis].max(1)))
                    .min(u64::from(level_shape[v_axis].saturating_sub(1)))
                        as u32;
                    let centre = [level_u / TILE, level_v / TILE];
                    (
                        [
                            centre[0].saturating_sub(1).max(visible_min[0]),
                            centre[1].saturating_sub(1).max(visible_min[1]),
                        ],
                        [
                            centre[0].saturating_add(1).min(visible_max[0]),
                            centre[1].saturating_add(1).min(visible_max[1]),
                        ],
                        format!("{}:{}", centre[0], centre[1]),
                    )
                };
                let measurement = label_tile_measurement_style(session, &layer);
                let review = label_tile_review_style(session, &layer);
                let color_key = layer
                    .color_domain
                    .as_ref()
                    .map_or("display", ngff_label_map::DomainId::as_str);
                let mut tiles = Vec::new();
                for ty in min[1]..=max[1] {
                    for tx in min[0]..=max[0] {
                        let sx = tx * TILE;
                        let sy = ty * TILE;
                        tiles.push(SliceTilePlacement {
                            src: label_plane_tile_url(
                                &origin,
                                &dataset,
                                &layer.summary.name,
                                plane,
                                level as u32,
                                tx,
                                ty,
                                generation,
                                true,
                                Some(id),
                                layer
                                    .selected
                                    .as_ref()
                                    .filter(|selected| selected.id == id)
                                    .and_then(|selected| selected.display_entity.as_ref()),
                                1.0,
                                cut,
                                session.timepoint.get(),
                                measurement
                                    .as_ref()
                                    .map(|(name, column, range)| (name.as_str(), *column, *range)),
                                review.as_ref().map(|style| {
                                    (
                                        style.objects.as_str(),
                                        style.toggled_only,
                                        style.revision,
                                        style.gate.as_ref(),
                                        style.highlight_gate.as_ref(),
                                    )
                                }),
                                Session::segment_map_revision(&layer),
                                layer.color_domain.as_ref(),
                                Session::identity_generation(&layer),
                                false,
                            ),
                            source_x: sx,
                            source_y: sy,
                            source_width: TILE.min(level_shape[h_axis] - sx),
                            source_height: TILE.min(level_shape[v_axis] - sy),
                        });
                    }
                }
                Some(LabelTileSet {
                    name: layer.summary.name.clone(),
                    key: format!(
                        "{}:{}:{id}:{color_key}:{}:{cut}:{level}:{generation}:{position_key}",
                        if selected_highlight {
                            "selected"
                        } else {
                            "hover"
                        },
                        layer.summary.name,
                        plane.route_token()
                    ),
                    content_key: TileContentKey {
                        dataset: dataset.clone(),
                        source: format!(
                            "label-{}:{}:{id}",
                            if selected_highlight {
                                "selected"
                            } else {
                                "hover"
                            },
                            layer.summary.name
                        ),
                        plane,
                        cut,
                        timepoint: session.timepoint.get(),
                        render_generation: generation,
                    },
                    level,
                    level_shape,
                    tiles,
                })
            })
            .collect()
    };
    let label_transform = move |level_shape: [u32; 3]| -> String {
        let Some(shape0) = session.voxel_shape.get() else {
            return String::new();
        };
        let Some((width, height, base_scale)) = geometry() else {
            return String::new();
        };
        let zoom = *session.zoom_2d.get().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let focus = session.focus.get();
        format!(
            "matrix({},0,0,{},{},{})",
            scale[0] * shape0[h_axis] as f64 / level_shape[h_axis].max(1) as f64,
            scale[1] * shape0[v_axis] as f64 / level_shape[v_axis].max(1) as f64,
            width * 0.5 - focus[h_axis] * scale[0],
            height * 0.5 - focus[v_axis] * scale[1]
        )
    };
    let active_label_tiles = RwSignal::new(Vec::<LabelTileSet>::new());
    let committed_label_tiles = RwSignal::new(Vec::<LabelTileSet>::new());
    // Full tile URLs are immutable content addresses: dataset, plane, cut, timepoint, render
    // generation and style are all encoded in them. DOM nodes can survive a keyed transition,
    // so readiness must outlive an individual `onload` closure as well.
    let loaded_label_tiles = StoredValue::new(HashSet::<String>::new());
    let pending_label_tiles = RwSignal::new(HashSet::<String>::new());
    let label_tile_epoch = RwSignal::new(0_u64);
    let label_progressive = RwSignal::new(false);
    Effect::new(move |_| {
        let desired = label_tile_sets();
        if active_label_tiles.get_untracked() == desired {
            return;
        }
        let committed = committed_label_tiles.get_untracked();
        label_progressive.set(
            !desired.is_empty()
                && desired.iter().all(|next| {
                    committed
                        .iter()
                        .any(|old| old.content_key == next.content_key)
                }),
        );
        label_tile_epoch.update(|epoch| *epoch = epoch.wrapping_add(1));
        let pending = desired
            .iter()
            .flat_map(|set| set.tiles.iter().map(|tile| tile.src.clone()))
            .filter(|url| !loaded_label_tiles.with_value(|loaded| loaded.contains(url)))
            .collect::<HashSet<_>>();
        pending_label_tiles.set(pending.clone());
        active_label_tiles.set(desired.clone());
        if pending.is_empty() {
            committed_label_tiles.set(desired);
        }
    });
    let active_tiles = RwSignal::new(None::<SliceTileSet>);
    let committed_tiles = RwSignal::new(None::<SliceTileSet>);
    let pending_tiles = RwSignal::new(HashSet::<String>::new());
    let tile_epoch = RwSignal::new(0_u64);
    let tile_progressive = RwSignal::new(false);
    Effect::new(move |_| {
        let desired = visible_tiles();
        if active_tiles.get_untracked() == desired {
            return;
        }
        tile_progressive.set(
            committed_tiles
                .get_untracked()
                .zip(desired.clone())
                .is_some_and(|(old, next)| old.content_key == next.content_key),
        );
        tile_epoch.update(|epoch| *epoch = epoch.wrapping_add(1));
        let pending = desired
            .as_ref()
            .map(|set| {
                set.tiles
                    .iter()
                    .map(|tile| tile.src.clone())
                    .filter(|url| {
                        !session.image_tile_loaded(
                            &session.dataset.get_untracked().unwrap_or_default(),
                            &session.source_revision.get_untracked(),
                            url,
                        )
                    })
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        pending_tiles.set(pending.clone());
        active_tiles.set(desired.clone());
        if pending.is_empty() {
            committed_tiles.set(desired);
        }
    });
    Effect::new(move |_| {
        let _ = session.feature_generation.get();
        if hidden()
            || session
                .object_layers
                .get_untracked()
                .iter()
                .all(|v| !v.visible)
        {
            return;
        }
        let Some(shape) = session.voxel_shape.get() else {
            return;
        };
        let Some((width, height, base_scale)) = geometry() else {
            return;
        };
        let zoom = *session.zoom_2d.get().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let focus = session.focus.get();
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let cut = session.crosshair.get()[cut_axis] as f64;
        let layers = session.object_layers.get_untracked();
        // The slab is a distance along the cut axis. XY needs Z positions to use it; the side
        // panes cut X or Y, which every table has.
        let slab = layers
            .iter()
            .filter(|v| v.visible && object_supports_cut(v.summary.has_z, plane))
            .map(|v| v.slab)
            .fold(0.0, f64::max);
        let mut bounds = [0.0; 6];
        bounds[2 * h_axis] = (focus[h_axis] - width * 0.5 / scale[0]).max(0.0);
        bounds[2 * h_axis + 1] = (focus[h_axis] + width * 0.5 / scale[0]).min(shape[h_axis] as f64);
        bounds[2 * v_axis] = (focus[v_axis] - height * 0.5 / scale[1]).max(0.0);
        bounds[2 * v_axis + 1] =
            (focus[v_axis] + height * 0.5 / scale[1]).min(shape[v_axis] as f64);
        // Positions are voxel indices, as in the XY pane: a zero slab still keeps the slice.
        bounds[2 * cut_axis] = cut - slab.max(0.5);
        bounds[2 * cut_axis + 1] = cut + slab.max(0.5);
        session.load_plane_objects(plane, bounds);
    });
    Effect::new(move |_| {
        let _ = session.layout_tick.get();
        let focus = session.focus.get();
        let zoom = *session.zoom_2d.get().get(plane);
        let cut = session.crosshair.get()[plane.axes().2] as f64;
        let Some(canvas) = object_canvas.get() else {
            return;
        };
        let Some((width, height, base_scale)) = geometry() else {
            return;
        };
        let gate = session.gate_editor.get();
        let trails = session.trails.with(|trails| trails.get(plane).clone());
        let selection = session.selected_track.get();
        let highlight_ids: HashSet<u64> = selection
            .as_ref()
            .and_then(|selection| selection.detail.as_ref())
            .map(|detail| detail.detections.iter().filter_map(|d| d.id).collect())
            .unwrap_or_default();
        let (back, forward) = session.trail_settings.get().window();
        let window = back.max(forward);
        let overlay = TrackOverlay {
            trails: &trails,
            now: session.timepoint.get(),
            window,
            highlight: selection
                .as_ref()
                .map(|selection| (selection.objects.as_str(), &highlight_ids)),
        };
        let counts = session.object_layers.with(|layers| {
            draw_object_overlay(
                &canvas,
                layers,
                [width, height],
                focus,
                base_scale.map(|value| value * zoom),
                plane,
                cut,
                gate.as_ref(),
                &overlay,
            )
        });
        session.object_drawn_counts.update(|by_plane| {
            if by_plane[pane_index] != counts {
                by_plane[pane_index] = counts;
            }
        });
    });
    Effect::new(move |_| {
        let Some(canvas) = sam_preview_canvas.get() else {
            return;
        };
        let mask = session
            .sam_work_area
            .get()
            .is_some_and(|area| area.plane == plane)
            .then(|| {
                let selected = session.sam_candidate.get();
                session.sam_preview.get().and_then(|preview| {
                    preview
                        .candidates
                        .into_iter()
                        .find(|candidate| candidate.candidate == selected)
                        .and_then(|candidate| candidate.mask)
                })
            })
            .flatten();
        if let Some(mask) = mask {
            let mut corrections = session.sam_corrections.get();
            let tool = session.annotation_tool.get();
            let draft = session.annotation_draft.get();
            if matches!(
                tool,
                AnnotationTool::SamCorrectionAdd
                    | AnnotationTool::SamCorrectionRemove
                    | AnnotationTool::SamCorrectionPick
            ) && !draft.is_empty()
            {
                let scale = geometry()
                    .map(|(_, _, base)| {
                        base.into_iter().fold(f64::INFINITY, f64::min)
                            * *session.zoom_2d.get().get(plane)
                    })
                    .unwrap_or(1.0)
                    .max(f64::EPSILON);
                let mode = match tool {
                    AnnotationTool::SamCorrectionAdd => SamMaskMode::Add,
                    AnnotationTool::SamCorrectionRemove => SamMaskMode::Subtract,
                    AnnotationTool::SamCorrectionPick => {
                        if sam_mask_value_at(&mask, &corrections, draft[0]).unwrap_or(false) {
                            SamMaskMode::Add
                        } else {
                            SamMaskMode::Subtract
                        }
                    }
                    _ => unreachable!(),
                };
                corrections.push(SamMaskStroke {
                    mode,
                    shape: SamMaskShape::Brush,
                    radius_level_zero: session.sam_brush_diameter.get() * 0.5 / scale,
                    points: draft,
                });
            }
            let corrected = apply_sam_preview_corrections(&mask, &corrections).unwrap_or(mask);
            draw_sam_mask_preview(&canvas, &corrected);
        } else {
            canvas.set_width(1);
            canvas.set_height(1);
        }
    });
    let last = StoredValue::new(None::<(i32, i32)>);
    // Only a primary-button pointer-down may complete a drawing gesture. In particular, a right
    // click or a browser-generated pointer-cancel must never finish a stale SAM-area draft.
    let active_pointer = StoredValue::new(None::<i32>);
    let pan_drag = StoredValue::new(false);
    let click_pan = StoredValue::new(None::<ClickPanGesture>);
    let annotation_drag = StoredValue::new(None::<AnnotationDrag>);
    let sam_brush_cursor = RwSignal::new(None::<[f64; 2]>);
    let sam_pick_mode = StoredValue::new(None::<SamMaskMode>);
    let proof_paint_cursor = RwSignal::new(None::<[f64; 2]>);
    let world_at = move |ev: &web_sys::PointerEvent| -> Option<([f64; 2], f64)> {
        let (width, height, base_scale) = geometry()?;
        let pane = node_ref.get_untracked()?;
        let rect = pane.get_bounding_client_rect();
        let zoom = *session.zoom_2d.get_untracked().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let hit_scale = scale.into_iter().fold(f64::INFINITY, f64::min);
        let focus = session.focus.get_untracked();
        let (h_axis, v_axis, _) = plane.axes();
        Some((
            [
                focus[h_axis] + (ev.client_x() as f64 - rect.left() - width * 0.5) / scale[0],
                focus[v_axis] + (ev.client_y() as f64 - rect.top() - height * 0.5) / scale[1],
            ],
            hit_scale,
        ))
    };
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        ev.prevent_default();
        active_pointer.set_value(Some(ev.pointer_id()));
        let tool = session.annotation_tool.get_untracked();
        if is_sam_tool(tool) && !session.selected_sam_model_supports(plane) {
            session.fail(format!(
                "The selected segmentation model does not support {} prompts",
                plane.label()
            ));
            return;
        }
        let panning = tool == AnnotationTool::Pan || session.temporary_pan.get_untracked();
        pan_drag.set_value(panning);
        if !panning {
            session.annotation_draft_plane.set(plane);
            let Some((at, scale)) = world_at(&ev) else {
                if is_sam_tool(tool) {
                    session
                        .fail("Cannot place a SAM prompt because this pane has no image geometry");
                }
                return;
            };
            if matches!(
                tool,
                AnnotationTool::SamPositive
                    | AnnotationTool::SamNegative
                    | AnnotationTool::SamBox
                    | AnnotationTool::SamPolygon
            ) || is_sam_brush_tool(tool)
            {
                let Some(area) = session.sam_work_area.get_untracked() else {
                    session.fail("Draw or select a SAM work area first");
                    return;
                };
                if area.plane != plane {
                    session.fail(format!(
                        "The active work area is on {}; select or draw one on {}",
                        area.plane.label(),
                        plane.label()
                    ));
                    return;
                }
                let displayed_cut = session.crosshair.get_untracked()[plane.axes().2];
                if displayed_cut != area.z {
                    session.fail(format!(
                        "The active work area is on {} slice {}; return to that slice before adding prompts",
                        plane.label(), area.z
                    ));
                    return;
                }
                let [x0, y0, x1, y1] = area.bounds.map(f64::from);
                if at[0] < x0 || at[1] < y0 || at[0] >= x1 || at[1] >= y1 {
                    session.fail("SAM prompts must be inside the active work area");
                    return;
                }
            }
            if let Some(target) = ev
                .current_target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            {
                let _ = target.set_pointer_capture(ev.pointer_id());
            }
            if tool == AnnotationTool::Select
                && session.proofread.with_untracked(|state| state.tool)
                    == Some(proofread::ProofTool::Paint)
            {
                session.annotation_draft.set(vec![at]);
                return;
            }
            if tool == AnnotationTool::SamCorrectionPick {
                let selected = session.sam_candidate.get_untracked();
                let sampled = session
                    .sam_preview
                    .get_untracked()
                    .and_then(|preview| {
                        preview
                            .candidates
                            .into_iter()
                            .find(|candidate| candidate.candidate == selected)
                            .and_then(|candidate| candidate.mask)
                    })
                    .and_then(|mask| {
                        sam_mask_value_at(&mask, &session.sam_corrections.get_untracked(), at)
                    });
                let Some(inside) = sampled else {
                    session.fail("The selected SAM candidate has no editable raster label");
                    session.annotation_draft.set(Vec::new());
                    return;
                };
                sam_pick_mode.set_value(Some(if inside {
                    SamMaskMode::Add
                } else {
                    SamMaskMode::Subtract
                }));
            }
            if matches!(
                tool,
                AnnotationTool::Point | AnnotationTool::SamPositive | AnnotationTool::SamNegative
            ) {
                click_pan.set_value(Some(ClickPanGesture {
                    tool,
                    at,
                    client: [ev.client_x(), ev.client_y()],
                    additive: ev.shift_key(),
                    annotation: None,
                }));
                last.set_value(Some((ev.client_x(), ev.client_y())));
                return;
            }
            match tool {
                AnnotationTool::Select => {
                    let cut_axis = plane.axes().2;
                    let cut = session.crosshair.get_untracked()[cut_axis] as i32;
                    let timepoint = session.timepoint.get_untracked() as i32;
                    let visible = session
                        .active_annotations()
                        .into_iter()
                        .filter(|item| item.at_orthogonal_plane(plane, cut, timepoint))
                        .collect::<Vec<_>>();
                    let selected = session
                        .selected_annotation
                        .get_untracked()
                        .and_then(|id| visible.iter().find(|item| item.id == id))
                        .cloned();
                    let chosen = selected
                        .filter(|item| item.contains(at[0], at[1], 8.0 / scale))
                        .or_else(|| {
                            qupath::pick_annotation(&visible, at[0], at[1], 8.0 / scale).cloned()
                        });
                    if chosen.as_ref().is_none_or(|item| item.locked) {
                        click_pan.set_value(Some(ClickPanGesture {
                            tool,
                            at,
                            client: [ev.client_x(), ev.client_y()],
                            additive: ev.shift_key(),
                            annotation: chosen.as_ref().map(|item| item.id),
                        }));
                        last.set_value(Some((ev.client_x(), ev.client_y())));
                    }
                    if let Some(item) = chosen.filter(|item| !item.locked) {
                        session.selected_annotation.set(Some(item.id));
                        let handle = selected_handle(&item, at, 8.0 / scale);
                        if ev.alt_key() {
                            if let Some((path, edge)) =
                                closest_annotation_edge(&item, at, 8.0 / scale)
                            {
                                let mut edited = item;
                                if edited.geometry.insert_vertex(path, edge, at) {
                                    session.remember_annotations();
                                    session.update_annotation(edited);
                                }
                            }
                        } else if ev.shift_key() {
                            if let AnnotationHandle::Vertex(path, vertex) = handle {
                                let mut edited = item;
                                if edited.geometry.remove_vertex(path, vertex) {
                                    session.remember_annotations();
                                    session.update_annotation(edited);
                                }
                            }
                        } else {
                            session.remember_annotations();
                            annotation_drag.set_value(Some(AnnotationDrag {
                                original: item,
                                start: at,
                                handle,
                            }));
                        }
                    }
                }
                AnnotationTool::Point => unreachable!("point clicks are deferred until pointer-up"),
                AnnotationTool::Polygon | AnnotationTool::Polyline | AnnotationTool::SamPolygon => {
                    let mut points = session.annotation_draft.get_untracked();
                    if matches!(tool, AnnotationTool::Polygon | AnnotationTool::SamPolygon)
                        && points.len() >= 3
                        && (points[0][0] - at[0]).hypot(points[0][1] - at[1]) < 8.0 / scale
                    {
                        if tool == AnnotationTool::SamPolygon {
                            session.finish_sam_polygon();
                        } else {
                            session.finish_annotation_draft();
                        }
                    } else {
                        points.push(at);
                        session.annotation_draft.set(points);
                    }
                }
                AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::Profile
                | AnnotationTool::SamArea => session.annotation_draft.set(vec![at, at]),
                AnnotationTool::FreehandRegion | AnnotationTool::FreehandLine => {
                    session.annotation_draft.set(vec![at])
                }
                AnnotationTool::SamPositive | AnnotationTool::SamNegative => {
                    unreachable!("SAM point clicks are deferred until pointer-up")
                }
                AnnotationTool::SamBox => session.annotation_draft.set(vec![at, at]),
                AnnotationTool::SamBrushAdd
                | AnnotationTool::SamBrushSubtract
                | AnnotationTool::SamBrushErase
                | AnnotationTool::SamCorrectionAdd
                | AnnotationTool::SamCorrectionRemove
                | AnnotationTool::SamCorrectionPick => session.annotation_draft.set(vec![at]),
                AnnotationTool::Pan => {}
            }
            return;
        }
        last.set_value(Some((ev.client_x(), ev.client_y())));
        if let Some(target) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let tool = session.annotation_tool.get_untracked();
        let brush_tool = is_sam_brush_tool(tool);
        if brush_tool
            && session
                .sam_work_area
                .get_untracked()
                .is_some_and(|area| area.plane == plane)
        {
            sam_brush_cursor.set(world_at(&ev).map(|(at, _)| at));
        } else {
            sam_brush_cursor.set(None);
        }
        let proof_paint = tool == AnnotationTool::Select
            && session.proofread.with_untracked(|state| state.tool)
                == Some(proofread::ProofTool::Paint);
        if proof_paint {
            proof_paint_cursor.set(world_at(&ev).map(|(at, _)| at));
        } else {
            proof_paint_cursor.set(None);
        }
        if ev.buttons() == 0 {
            if let (Some((at, _)), Some(shape)) =
                (world_at(&ev), session.voxel_shape.get_untracked())
            {
                let (h_axis, v_axis, cut_axis) = plane.axes();
                if at[0] >= 0.0
                    && at[1] >= 0.0
                    && at[0] < shape[h_axis] as f64
                    && at[1] < shape[v_axis] as f64
                {
                    let xyz = plane.frame().plane_to_xyz(
                        [at[0].floor() as u32, at[1].floor() as u32],
                        session.crosshair.get_untracked()[cut_axis],
                    );
                    session.inspect_hovered_labels(plane, xyz);
                } else {
                    session.clear_hovered_labels();
                }
            }
        }
        if let Some(pending) = click_pan.get_value() {
            if ev.buttons() & 1 == 0 {
                return;
            }
            let distance = f64::from(ev.client_x() - pending.client[0])
                .hypot(f64::from(ev.client_y() - pending.client[1]));
            if !pan_drag.get_value() && distance < 4.0 {
                return;
            }
            pan_drag.set_value(true);
        }
        if !pan_drag.get_value() {
            if ev.buttons() & 1 == 0 {
                return;
            }
            let Some((mut at, _)) = world_at(&ev) else {
                return;
            };
            if tool == AnnotationTool::SamBox || is_sam_brush_tool(tool) {
                if let Some(area) = session.sam_work_area.get_untracked() {
                    at[0] = at[0].clamp(
                        f64::from(area.bounds[0]),
                        f64::from(area.bounds[2]) - f64::EPSILON,
                    );
                    at[1] = at[1].clamp(
                        f64::from(area.bounds[1]),
                        f64::from(area.bounds[3]) - f64::EPSILON,
                    );
                }
            }
            match tool {
                AnnotationTool::Select => {
                    if proof_paint {
                        session.annotation_draft.update(|points| {
                            if points
                                .last()
                                .is_none_or(|last| (last[0] - at[0]).hypot(last[1] - at[1]) >= 0.5)
                            {
                                points.push(at);
                            }
                        });
                    } else if let Some(drag) = annotation_drag.get_value() {
                        let edited = move_annotation_drag(&drag, at);
                        session.annotation_layers.update(|layers| {
                            if let Some(layer) = layers.iter_mut().find(|layer| {
                                Some(layer.id) == session.annotation_layer.get_untracked()
                            }) {
                                if let Some(item) = layer
                                    .annotations
                                    .iter_mut()
                                    .find(|item| item.id == edited.id)
                                {
                                    *item = edited;
                                }
                            }
                        });
                    }
                }
                AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::Profile
                | AnnotationTool::SamArea => session.annotation_draft.update(|points| {
                    if points.len() == 2 {
                        points[1] = at;
                    }
                }),
                AnnotationTool::FreehandRegion | AnnotationTool::FreehandLine => {
                    session.annotation_draft.update(|points| {
                        if points
                            .last()
                            .is_none_or(|last| (last[0] - at[0]).hypot(last[1] - at[1]) >= 0.5)
                        {
                            points.push(at);
                        }
                    })
                }
                AnnotationTool::SamBox => session.annotation_draft.update(|points| {
                    if points.len() == 2 {
                        points[1] = at;
                    }
                }),
                AnnotationTool::SamBrushAdd
                | AnnotationTool::SamBrushSubtract
                | AnnotationTool::SamBrushErase
                | AnnotationTool::SamCorrectionAdd
                | AnnotationTool::SamCorrectionRemove
                | AnnotationTool::SamCorrectionPick => session.annotation_draft.update(|points| {
                    if points
                        .last()
                        .is_none_or(|last| (last[0] - at[0]).hypot(last[1] - at[1]) >= 0.5)
                    {
                        points.push(at);
                    }
                }),
                _ => {}
            }
            return;
        }
        let Some((lx, ly)) = last.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            return;
        }
        let (x, y) = (ev.client_x(), ev.client_y());
        last.set_value(Some((x, y)));
        let Some((_, _, base_scale)) = geometry() else {
            return;
        };
        let zoom = *session.zoom_2d.get_untracked().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let mut focus = session.focus.get_untracked();
        focus[h_axis] -= (x - lx) as f64 / scale[0];
        focus[v_axis] -= (y - ly) as f64 / scale[1];
        session.set_focus(focus);
    };
    let on_up = move |ev: web_sys::PointerEvent| {
        if active_pointer.get_value() != Some(ev.pointer_id()) {
            return;
        }
        active_pointer.set_value(None);
        ev.prevent_default();
        last.set_value(None);
        let was_panning = pan_drag.get_value();
        pan_drag.set_value(false);
        if let Some(pending) = click_pan.get_value() {
            click_pan.set_value(None);
            if !was_panning {
                match pending.tool {
                    AnnotationTool::Point => session.add_annotation(Annotation {
                        geometry: Geometry::Point(pending.at),
                        plane: AnnotationPlane::at(
                            session.crosshair.get_untracked()[plane.axes().2] as i32,
                            session.timepoint.get_untracked() as i32,
                        ),
                        orthogonal_plane: plane,
                        ..Annotation::default()
                    }),
                    AnnotationTool::SamPositive | AnnotationTool::SamNegative => {
                        session.edit_sam_prompts(|prompts| {
                            prompts.points.push(SamPointPrompt {
                                xy: pending.at,
                                positive: pending.tool == AnnotationTool::SamPositive,
                            });
                        });
                    }
                    AnnotationTool::Select => {
                        session.selected_annotation.set(pending.annotation);
                        if pending.annotation.is_none() {
                            let cut_axis = plane.axes().2;
                            let xyz = plane.frame().plane_to_xyz(
                                [
                                    pending.at[0].max(0.0).floor() as u32,
                                    pending.at[1].max(0.0).floor() as u32,
                                ],
                                session.crosshair.get_untracked()[cut_axis],
                            );
                            let scale = world_at(&ev).map(|(_, scale)| scale).unwrap_or(1.0);
                            session.inspect_features(
                                xyz,
                                plane,
                                pending.at,
                                1.0 / scale,
                                pending.additive,
                            );
                        }
                    }
                    _ => {
                        unreachable!("only click tools and empty Select create click-pan gestures")
                    }
                }
            }
            return;
        }
        if was_panning {
            return;
        }
        let tool = session.annotation_tool.get_untracked();
        if tool == AnnotationTool::Select
            && session.proofread.with_untracked(|state| state.tool)
                == Some(proofread::ProofTool::Paint)
        {
            let points = session.annotation_draft.get_untracked();
            session.annotation_draft.set(Vec::new());
            if let Some(first) = points.first().copied() {
                let scale = world_at(&ev)
                    .map(|(_, scale)| scale)
                    .unwrap_or(1.0)
                    .max(f64::EPSILON);
                let diameter = session
                    .proofread
                    .with_untracked(|state| state.paint_diameter)
                    / scale;
                let cut_axis = plane.axes().2;
                let sample_xyz = plane.frame().plane_to_xyz(
                    [
                        first[0].floor().max(0.0) as u32,
                        first[1].floor().max(0.0) as u32,
                    ],
                    session.crosshair.get_untracked()[cut_axis],
                );
                session.paint_label_stroke(plane, points, diameter, sample_xyz);
            }
            return;
        }
        if tool == AnnotationTool::Select {
            if let Some(drag) = annotation_drag.get_value() {
                annotation_drag.set_value(None);
                if let Some((at, _)) = world_at(&ev) {
                    if (at[0] - drag.start[0]).hypot(at[1] - drag.start[1]) > 1e-6 {
                        session.update_annotation(move_annotation_drag(&drag, at));
                    }
                }
            }
        } else if tool == AnnotationTool::Profile {
            let points = session.annotation_draft.get_untracked();
            if points.len() == 2
                && (points[0][0] - points[1][0]).hypot(points[0][1] - points[1][1]) > 1e-6
            {
                let level = session
                    .voxel_shape
                    .get_untracked()
                    .zip(Some(session.pyramid_shapes_xyz.get_untracked()))
                    .filter(|(_, levels)| !levels.is_empty())
                    .map(|(shape, levels)| {
                        let pane = node_ref
                            .get_untracked()
                            .expect("orthogonal pane is mounted");
                        let (width, height) = physical_size(&pane);
                        plane_tile_level(
                            plane,
                            shape,
                            &levels,
                            [width, height],
                            *session.zoom_2d.get_untracked().get(plane),
                            session.voxel_spacing.get_untracked(),
                        ) as u32
                    })
                    .unwrap_or(0);
                session.request_line_profile(plane, [points[0], points[1]], level);
                session.annotation_draft.set(Vec::new());
            }
        } else if matches!(
            tool,
            AnnotationTool::Rectangle
                | AnnotationTool::Ellipse
                | AnnotationTool::FreehandRegion
                | AnnotationTool::FreehandLine
        ) {
            if session.annotation_draft.get_untracked().len() > 1 {
                session.finish_annotation_draft();
            }
        } else if tool == AnnotationTool::SamArea {
            let points = session.annotation_draft.get_untracked();
            if points.len() == 2
                && (points[0][0] - points[1][0]).hypot(points[0][1] - points[1][1]) > 1e-6
            {
                session.create_sam_work_area(plane, [points[0], points[1]]);
            } else {
                session.annotation_draft.set(Vec::new());
            }
        } else if tool == AnnotationTool::SamBox {
            let points = session.annotation_draft.get_untracked();
            if points.len() == 2
                && (points[0][0] - points[1][0]).hypot(points[0][1] - points[1][1]) > 1e-6
            {
                let min_xy = [
                    points[0][0].min(points[1][0]),
                    points[0][1].min(points[1][1]),
                ];
                let max_xy = [
                    points[0][0].max(points[1][0]),
                    points[0][1].max(points[1][1]),
                ];
                session.edit_sam_prompts(|prompts| {
                    prompts.boxes.push(SamBoxPrompt { min_xy, max_xy })
                });
            }
            session.annotation_draft.set(Vec::new());
        } else if is_sam_brush_tool(tool) {
            let points = session.annotation_draft.get_untracked();
            if !points.is_empty() {
                let mode = match tool {
                    AnnotationTool::SamBrushAdd | AnnotationTool::SamCorrectionAdd => {
                        SamMaskMode::Add
                    }
                    AnnotationTool::SamBrushSubtract | AnnotationTool::SamCorrectionRemove => {
                        SamMaskMode::Subtract
                    }
                    AnnotationTool::SamCorrectionPick => {
                        sam_pick_mode.get_value().unwrap_or(SamMaskMode::Subtract)
                    }
                    _ => SamMaskMode::Erase,
                };
                let scale = world_at(&ev).map(|(_, scale)| scale).unwrap_or(1.0);
                let radius_level_zero = session.sam_brush_diameter.get_untracked() * 0.5 / scale;
                let stroke = SamMaskStroke {
                    mode,
                    shape: SamMaskShape::Brush,
                    radius_level_zero,
                    points,
                };
                if matches!(
                    tool,
                    AnnotationTool::SamCorrectionAdd
                        | AnnotationTool::SamCorrectionRemove
                        | AnnotationTool::SamCorrectionPick
                ) {
                    session
                        .sam_corrections
                        .update(|strokes| strokes.push(stroke));
                    session.sam_correction_redo.set(Vec::new());
                } else {
                    session.edit_sam_prompts(|prompts| prompts.mask_strokes.push(stroke));
                }
            }
            session.annotation_draft.set(Vec::new());
            sam_pick_mode.set_value(None);
        }
    };
    let on_cancel = move |ev: web_sys::PointerEvent| {
        if active_pointer.get_value() != Some(ev.pointer_id()) {
            return;
        }
        active_pointer.set_value(None);
        last.set_value(None);
        pan_drag.set_value(false);
        click_pan.set_value(None);
        annotation_drag.set_value(None);
        sam_pick_mode.set_value(None);
        if !matches!(
            session.annotation_tool.get_untracked(),
            AnnotationTool::Polygon | AnnotationTool::Polyline | AnnotationTool::SamPolygon
        ) {
            session.annotation_draft.set(Vec::new());
        }
    };
    let on_double = move |ev: web_sys::MouseEvent| {
        if matches!(
            session.annotation_tool.get_untracked(),
            AnnotationTool::Polygon | AnnotationTool::Polyline | AnnotationTool::SamPolygon
        ) {
            ev.prevent_default();
            if session.annotation_tool.get_untracked() == AnnotationTool::SamPolygon {
                session.finish_sam_polygon();
            } else {
                session.finish_annotation_draft();
            }
        }
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        ev.prevent_default();
        if ev.shift_key()
            && session.annotation_tool.get_untracked() == AnnotationTool::Select
            && session.proofread.with_untracked(|state| state.tool)
                == Some(proofread::ProofTool::Paint)
        {
            let factor = (-ev.delta_y() * 0.002).exp();
            session.proofread.update(|state| {
                state.paint_diameter = (state.paint_diameter * factor).clamp(2.0, 512.0)
            });
            return;
        }
        if ev.shift_key() && is_sam_brush_tool(session.annotation_tool.get_untracked()) {
            let factor = (-ev.delta_y() * 0.002).exp();
            session
                .sam_brush_diameter
                .update(|diameter| *diameter = (*diameter * factor).clamp(2.0, 512.0));
            return;
        }
        let Some((width, height, base_scale)) = geometry() else {
            return;
        };
        let Some(pane) = node_ref.get_untracked() else {
            return;
        };
        let cursor = if session.centered_2d_zoom.get_untracked() {
            (0.0, 0.0)
        } else {
            let rect = pane.get_bounding_client_rect();
            (
                ev.client_x() as f64 - rect.left() - width * 0.5,
                ev.client_y() as f64 - rect.top() - height * 0.5,
            )
        };
        let old_zoom = *session.zoom_2d.get_untracked().get(plane);
        let candidate = old_zoom * (1.0 - ev.delta_y() * 0.001);
        let new_zoom = if candidate.is_finite() {
            candidate.max(0.25)
        } else {
            old_zoom
        };
        // In linked-plane mode the shared focus stays fixed. Pointer mode instead keeps the
        // voxel under the cursor under the cursor.
        let old_scale = base_scale.map(|value| value * old_zoom);
        let new_scale = base_scale.map(|value| value * new_zoom);
        let mut focus = session.focus.get_untracked();
        focus[h_axis] += cursor.0 / old_scale[0] - cursor.0 / new_scale[0];
        focus[v_axis] += cursor.1 / old_scale[1] - cursor.1 / new_scale[1];
        session
            .zoom_2d
            .update(|zoom| *zoom.get_mut(plane) = new_zoom);
        let old_crosshair = session.crosshair.get_untracked();
        session.set_focus(focus);
        // A wheel step at the pane centre does not move the crosshair, but it can still cross a
        // pyramid threshold and must ask the server for the newly appropriate source level.
        if !session.uses_plane_tile_cache() && session.crosshair.get_untracked() == old_crosshair {
            session.request_orthogonal();
        }
    };
    let on_context = move |ev: web_sys::MouseEvent| {
        let Some((width, height, base_scale)) = geometry() else {
            return;
        };
        let Some(pane) = node_ref.get_untracked() else {
            return;
        };
        let rect = pane.get_bounding_client_rect();
        let zoom = *session.zoom_2d.get_untracked().get(plane);
        let scale = base_scale.map(|value| value * zoom);
        let hit_scale = scale.into_iter().fold(f64::INFINITY, f64::min);
        let focus = session.focus.get_untracked();
        let (h_axis, v_axis, _) = plane.axes();
        let at = [
            focus[h_axis] + (ev.client_x() as f64 - rect.left() - width * 0.5) / scale[0],
            focus[v_axis] + (ev.client_y() as f64 - rect.top() - height * 0.5) / scale[1],
        ];
        {
            let active_area = session.sam_work_area.get_untracked();
            let active = active_area.as_ref().map(|area| area.id.clone());
            let point_index = active_area
                .as_ref()
                .filter(|area| area.plane == plane)
                .and_then(|_| {
                    session
                        .sam_prompts
                        .get_untracked()
                        .points
                        .iter()
                        .enumerate()
                        .map(|(index, point)| {
                            (index, (point.xy[0] - at[0]).hypot(point.xy[1] - at[1]))
                        })
                        .filter(|(_, distance)| *distance <= 10.0 / hit_scale)
                        .min_by(|left, right| left.1.total_cmp(&right.1))
                        .map(|(index, _)| index)
                });
            if let (Some(area), Some(point_index)) = (active_area.as_ref(), point_index) {
                ev.prevent_default();
                session.object_context_menu.set(None);
                session.sam_area_context_menu.set(Some(SamAreaContextMenu {
                    client: [ev.client_x(), ev.client_y()],
                    id: area.id.clone(),
                    name: area.name.clone(),
                    point_index: Some(point_index),
                }));
                return;
            }
            let area = session
                .sam_work_areas
                .get_untracked()
                .into_iter()
                .filter(|area| {
                    if area.plane != plane {
                        return false;
                    }
                    let [x0, y0, x1, y1] = area.bounds.map(f64::from);
                    at[0] >= x0 && at[0] < x1 && at[1] >= y0 && at[1] < y1
                })
                .min_by_key(|area| {
                    let [x0, y0, x1, y1] = area.bounds;
                    (
                        active.as_ref() != Some(&area.id),
                        u64::from(x1 - x0) * u64::from(y1 - y0),
                    )
                });
            if let Some(area) = area {
                ev.prevent_default();
                session.object_context_menu.set(None);
                session.sam_area_context_menu.set(Some(SamAreaContextMenu {
                    client: [ev.client_x(), ev.client_y()],
                    id: area.id,
                    name: area.name,
                    point_index: None,
                }));
                return;
            }
        }
        session.sam_area_context_menu.set(None);
        let mut nearest = None::<(f64, ObjectContextMenu)>;
        for layer in session
            .object_layers
            .get_untracked()
            .into_iter()
            .filter(|layer| layer.visible)
        {
            let points = layer.plane_points.get(plane);
            let (h_axis, v_axis, _) = plane.axes();
            for point in points {
                let Some(id) = point.id else { continue };
                let coordinates = [point.x, point.y, point.z];
                let distance = (coordinates[h_axis] - at[0]).hypot(coordinates[v_axis] - at[1]);
                if distance <= layer.size / hit_scale * 1.5
                    && nearest.as_ref().is_none_or(|nearest| distance < nearest.0)
                {
                    nearest = Some((
                        distance,
                        ObjectContextMenu {
                            client: [ev.client_x(), ev.client_y()],
                            object_name: layer.summary.name.clone(),
                            id,
                            toggled: point.toggled,
                            centroid: [point.x, point.y, point.z],
                            label_only: false,
                            proof: None,
                        },
                    ));
                }
            }
        }
        if let Some((_, menu)) = nearest {
            ev.prevent_default();
            session.sam_area_context_menu.set(None);
            session.object_context_menu.set(Some(menu));
        } else if at[0] >= 0.0 && at[1] >= 0.0 {
            ev.prevent_default();
            let cut_axis = plane.axes().2;
            let xyz = plane.frame().plane_to_xyz(
                [at[0].floor() as u32, at[1].floor() as u32],
                session.crosshair.get_untracked()[cut_axis],
            );
            session.open_label_context(xyz[0], xyz[1], xyz[2], [ev.client_x(), ev.client_y()]);
        }
    };
    view! {
        <div
            class="pane ortho"
            class:panning=move || session.annotation_tool.get() == AnnotationTool::Pan
                || session.temporary_pan.get()
            class:hidden-pane=hidden
            node_ref=node_ref
            on:pointerdown=on_down
            on:pointermove=on_move
            on:pointerup=on_up
            on:pointercancel=on_cancel
            on:dragstart=move |ev: web_sys::DragEvent| ev.prevent_default()
            on:pointerleave=move |_| {
                sam_brush_cursor.set(None);
                proof_paint_cursor.set(None);
                session.clear_hovered_labels();
            }
            on:dblclick=on_double
            on:wheel=on_wheel
            on:contextmenu=on_context
        >
            {move || match (image(), is_viewport(), cached_view_placement(), placement()) {
                (Some(src), true, Some((left, top, width, height)), _) => view! {
                    <img class="slice-image cached-slice" src=src alt=plane.label() draggable="false"
                        style:left=format!("{left}px") style:top=format!("{top}px")
                        style:width=format!("{width}px") style:height=format!("{height}px")/>
                }.into_any(),
                // A viewport frame from another cut/timepoint/recipe is not a useful fallback.
                // Source tiles will progressively fill this pane with the requested content.
                (Some(_), true, None, _) => view! { <span></span> }.into_any(),
                (Some(src), false, _, Some((left, top, width, height))) => view! {
                    <img class="slice-image" src=src alt=plane.label() draggable="false"
                        style:left=format!("{left}px") style:top=format!("{top}px")
                        style:width=format!("{width}px") style:height=format!("{height}px")/>
                }.into_any(),
                (Some(src), _, _, _) => view! { <img class="pane-image" src=src alt=plane.label() draggable="false"/> }.into_any(),
                (None, _, _, _) => view! { <div class="pane-empty">"waiting for slices…"</div> }.into_any(),
            }}
            <ProgressiveImageLayer
                resource_key=Callback::new(move |_| DatasetResourceKey {
                    dataset_id: session.dataset.get_untracked().unwrap_or_default(),
                    source_revision: session.source_revision.get_untracked(),
                })
                active=active_tiles committed=committed_tiles pending=pending_tiles epoch=tile_epoch
                progressive=tile_progressive tile_transform=Callback::new(move |level| tile_layer_transform(level))/>
            {move||committed_label_tiles.get().into_iter().map(|set|{
                let opacity_name=set.name.clone();
                view!{
                <div class="slice-tile-layer label-tiles" data-layer=set.key style:transform=label_transform(set.level_shape)
                    style:opacity=move || if pending_label_tiles.get().is_empty(){"0".into()}else if opacity_name.starts_with("@job-preview:") {"0.72".into()} else {session.label_layers.get().iter().find(|layer|layer.summary.name==opacity_name).map(|layer|layer.opacity).unwrap_or(0.0).to_string()}>
                    {set.tiles.into_iter().map(|tile|view!{<img class="slice-tile loaded" src=tile.src draggable="false" style:left=format!("{}px",tile.source_x) style:top=format!("{}px",tile.source_y) style:width=format!("{}px",tile.source_width) style:height=format!("{}px",tile.source_height)/>}).collect_view()}
                </div>
            }}).collect_view()}
            {move||active_label_tiles.get().into_iter().map(|set|{
                let opacity_name=set.name.clone();
                let epoch=label_tile_epoch.get();
                view!{
                <div class="slice-tile-layer label-tiles" data-layer=set.key
                    style:transform=label_transform(set.level_shape)
                    style:opacity=move || if !label_progressive.get()&&!pending_label_tiles.get().is_empty(){"0".into()}else if opacity_name.starts_with("@job-preview:") {"0.72".into()} else {session.label_layers.get().iter().find(|layer|layer.summary.name==opacity_name).map(|layer|layer.opacity).unwrap_or(0.0).to_string()}>
                    {set.tiles.into_iter().map(|tile|{
                        let src=tile.src.clone();
                        let loaded=RwSignal::new(loaded_label_tiles.with_value(|urls|urls.contains(&src)));
                        view!{<img class="slice-tile" class:loaded=move||loaded.get() src=tile.src draggable="false"
                            on:load=move |_| {
                                loaded.set(true);
                                loaded_label_tiles.update_value(|urls|{urls.insert(src.clone());});
                                if label_tile_epoch.get_untracked()!=epoch{return;}
                                let mut complete=false;
                                pending_label_tiles.update(|pending|if pending.remove(&src){complete=pending.is_empty()});
                                if complete{
                                    committed_label_tiles.set(active_label_tiles.get_untracked());
                                }
                            }
                            style:left=format!("{}px",tile.source_x) style:top=format!("{}px",tile.source_y)
                            style:width=format!("{}px",tile.source_width) style:height=format!("{}px",tile.source_height)/>}
                    }).collect_view()}
                </div>
            }}).collect_view()}
            <For
                each=hover_label_tile_sets
                key=|set|set.key.clone()
                children=move|set|{
                    let level_shape=set.level_shape;
                    let selected=set.key.starts_with("selected:");
                    view!{
                        <div class="slice-tile-layer label-hover-border" class:selected-label-border=selected data-layer=set.key
                            style:transform=move||label_transform(level_shape)>
                            {set.tiles.into_iter().map(|tile|view!{
                                <img class="slice-tile loaded" src=tile.src draggable="false"
                                    style:left=format!("{}px",tile.source_x) style:top=format!("{}px",tile.source_y)
                                    style:width=format!("{}px",tile.source_width) style:height=format!("{}px",tile.source_height)/>
                            }).collect_view()}
                        </div>
                    }
                }
            />
            <canvas class="object-overlay" node_ref=object_canvas></canvas>
            <canvas class="sam-preview-raster" node_ref=sam_preview_canvas style=move || {
                let selected = session.sam_candidate.get();
                let mask_geometry = session.sam_work_area.get()
                    .is_some_and(|area| area.plane == plane).then(|| {
                    session.sam_preview.with(|preview| preview.as_ref().and_then(|preview| {
                        preview.candidates.iter()
                            .find(|candidate| candidate.candidate == selected)
                            .and_then(|candidate| candidate.mask.as_ref())
                            .map(|mask| (mask.origin_xy, mask.extent_xy))
                    }))
                }).flatten();
                let Some(((origin, extent), (left, top, width, height), shape)) =
                    mask_geometry.zip(placement()).zip(session.voxel_shape.get())
                        .map(|((geometry, placement), shape)| (geometry, placement, shape))
                else { return "display:none".to_owned(); };
                let (h_axis, v_axis, _) = plane.axes();
                let x = left + origin[0] / f64::from(shape[h_axis].max(1)) * width;
                let y = top + origin[1] / f64::from(shape[v_axis].max(1)) * height;
                let w = extent[0] / f64::from(shape[h_axis].max(1)) * width;
                let h = extent[1] / f64::from(shape[v_axis].max(1)) * height;
                format!("left:{x}px;top:{y}px;width:{w}px;height:{h}px")
            }></canvas>
            {move || {
                let (Some(shape), Some((left, top, width, height))) = (session.voxel_shape.get(), placement()) else { return view! { <span></span> }.into_any() };
                let (h_axis, _, _) = plane.axes();
                let scale = width / shape[h_axis].max(1) as f64;
                let cut = session.crosshair.get()[plane.axes().2] as i32;
                let timepoint = session.timepoint.get() as i32;
                let selected = session.selected_annotation.get();
                let layers = session.annotation_layers.get();
                let active_id = session.annotation_layer.get();
                let current_style = session.current_annotation_style();
                let saved_styles = session.annotation_styles.get_value();
                let visible = layers.into_iter().filter(|layer| layer.visible).flat_map(|layer| {
                    let active = Some(layer.id) == active_id;
                    let style = if active { current_style.clone() } else { saved_styles.get(&layer.id).cloned().unwrap_or_default() };
                    layer.annotations.into_iter().filter_map(move |item| {
                        if !style.filter.as_ref().is_none_or(|name| &item.label == name) {
                            return None;
                        }
                        let owning_plane = item.orthogonal_plane == plane;
                        let geometry = item.geometry_in_orthogonal_plane(
                            plane,
                            cut as f64,
                            timepoint,
                            style.slab.max(0.5),
                        )?;
                        if owning_plane && annotation_z_fade(&item, cut, style.slab) <= 0.0 {
                            return None;
                        }
                        let mut display = item;
                        display.geometry = geometry;
                        if !owning_plane {
                            display.nucleus = None;
                        }
                        Some((active, display, style.clone(), owning_plane))
                    })
                }).collect::<Vec<_>>();
                let draft = if session.annotation_draft_plane.get() == plane {
                    session.annotation_draft.get()
                } else {
                    Vec::new()
                };
                let draft_path = if draft.is_empty() { String::new() } else {
                    // Preview drag-defined shapes with the same geometry that will be saved.
                    // Treating every two-point draft as a line made a rectangle appear as a
                    // diagonal until pointer-up, even though pointer-up stored a rectangle.
                    let tool = session.annotation_tool.get();
                    let preview_tool = match tool {
                        AnnotationTool::SamArea | AnnotationTool::SamBox => AnnotationTool::Rectangle,
                        AnnotationTool::SamPolygon => AnnotationTool::Polygon,
                        _ => tool,
                    };
                    if is_sam_brush_tool(tool)
                        || (tool == AnnotationTool::Select
                            && session.proofread.with(|state| state.tool)
                                == Some(proofread::ProofTool::Paint))
                    {
                        String::new()
                    } else {
                        let geometry = annotation_geometry(preview_tool, &draft).map(|(geometry, _)| geometry)
                            .unwrap_or_else(|| if draft.len() == 1 { Geometry::Point(draft[0]) } else { Geometry::LineString(draft.clone()) });
                        annotation_svg_path(&geometry, current_style.point_size * 0.5/scale)
                    }
                };
                let sam = session.sam_prompts.get();
                // Split seeds on this plane's current cut, at voxel centres.
                let proof_seeds = {
                    let (h_axis, v_axis, cut_axis) = plane.axes();
                    let shown = session.crosshair.get()[cut_axis];
                    session.proofread.with(|state| {
                        if state.tool != Some(proofread::ProofTool::Split) {
                            return Vec::new();
                        }
                        [(0u8, &state.seeds_a), (1u8, &state.seeds_b)]
                            .into_iter()
                            .flat_map(|(side, seeds)| seeds.iter().map(move |seed| (side, *seed)))
                            .filter(|(_, seed)| seed[cut_axis] == shown)
                            .map(|(side, seed)| ([seed[h_axis] as f64 + 0.5, seed[v_axis] as f64 + 0.5], side))
                            .collect::<Vec<_>>()
                    })
                };
                let selected_sam_area = session.sam_work_area.get();
                let active_sam_area = selected_sam_area.as_ref().map(|area| area.id.clone());
                let sam_visible = session.sam_work_area.get().is_some_and(|area| area.plane == plane);
                let mut sam_areas = session.sam_work_areas.get();
                // The selected area is also authoritative local state. Keep drawing it even if a
                // delayed list response omitted it; generation checks normally reject that
                // response, and this makes the overlay robust during any future list transition.
                if let Some(area) = selected_sam_area {
                    if !sam_areas.iter().any(|item| item.id == area.id) {
                        sam_areas.push(area);
                    }
                }
                let selected_candidate = session.sam_candidate.get();
                // Production masks are painted by the raster canvas. This path remains only for
                // the deterministic development fallback, which has a boundary but no mask.
                let sam_preview_path = sam_visible.then(|| session.sam_preview.get()).flatten()
                    .and_then(|preview| preview.candidates.into_iter()
                        .find(|candidate| candidate.candidate == selected_candidate))
                    .and_then(|candidate| (candidate.mask.is_none() && !candidate.boundary.is_empty())
                        .then(|| annotation_svg_path(
                            &Geometry::Polygon(vec![candidate.boundary]), 1.0 / scale,
                        )))
                    .unwrap_or_default();
                let sam_strokes = sam.mask_strokes.iter().map(|stroke| {
                    let geometry = match stroke.shape {
                        SamMaskShape::Brush => Geometry::LineString(stroke.points.clone()),
                        SamMaskShape::Polygon => Geometry::Polygon(vec![stroke.points.clone()]),
                    };
                    let path = annotation_svg_path(&geometry, stroke.radius_level_zero.max(1.0 / scale));
                    let (class, color) = match stroke.mode {
                        SamMaskMode::Add => ("add", "#52e38c"),
                        SamMaskMode::Subtract => ("subtract", "#ff6b78"),
                        SamMaskMode::Erase => ("erase", "#dddddd"),
                    };
                    let width = match stroke.shape { SamMaskShape::Brush => stroke.radius_level_zero * 2.0, SamMaskShape::Polygon => 2.0 / scale };
                    let fill = if stroke.shape == SamMaskShape::Polygon { color } else { "none" };
                    (path, width, class, color, fill)
                }).collect::<Vec<_>>();
                let proof_paint_active = session.proofread.with(|state| state.tool)
                    == Some(proofread::ProofTool::Paint)
                    && session.annotation_tool.get() == AnnotationTool::Select;
                let proof_paint_width = session.proofread.with(|state| state.paint_diameter) / scale;
                let proof_paint_path = if proof_paint_active && !draft.is_empty() {
                    annotation_svg_path(&Geometry::LineString(draft.clone()), proof_paint_width * 0.5)
                } else {
                    String::new()
                };
                let profile_display = session.line_profile.get().filter(|profile| profile.plane == plane).map(|profile| {
                    let midpoint = [
                        (profile.line[0][0] + profile.line[1][0]) * 0.5,
                        (profile.line[0][1] + profile.line[1][1]) * 0.5 - 8.0 / scale,
                    ];
                    let label = profile.response.as_ref().map(profile_length_label).unwrap_or_else(|| {
                        format!("{:.1} px", (profile.line[1][0] - profile.line[0][0])
                            .hypot(profile.line[1][1] - profile.line[0][1]))
                    });
                    (
                        annotation_svg_path(
                            &Geometry::LineString(profile.line.to_vec()),
                            current_style.point_size * 0.5 / scale,
                        ),
                        midpoint,
                        label,
                    )
                });
                let profile_path = profile_display.as_ref().map(|display| display.0.clone()).unwrap_or_default();
                let profile_midpoint = profile_display.as_ref().map(|display| display.1).unwrap_or_default();
                let profile_label = profile_display.map(|display| display.2).unwrap_or_default();
                view! {
                    <svg class="annotation-overlay" style:left=format!("{left}px") style:top=format!("{top}px")
                        style:width=format!("{width}px") style:height=format!("{height}px")
                        viewBox=format!("0 0 {} {}", shape[h_axis], shape[plane.axes().1]) preserveAspectRatio="none">
                        {visible.into_iter().map(|(active, item, style, owning_plane)| {
                            let is_selected = active && owning_plane && selected == Some(item.id) && item.at_orthogonal_plane(plane, cut, timepoint);
                            let color = item.effective_color().unwrap_or_else(|| if style.color_by_class && !item.label.is_empty() { qupath::class_color(&item.label) } else { style.class_color });
                            let stroke = format!("rgb({},{},{})", color[0], color[1], color[2]);
                            let stroke_width = item.stroke_width.map(|world| (world * scale).max(0.5)).unwrap_or(2.0);
                            let fill_color = if style.filled && matches!(item.geometry, Geometry::Polygon(_) | Geometry::MultiPolygon(_)) { stroke.clone() } else { "none".into() };
                            let radius = if style.world_radius { style.class_radii.get(&item.label).copied().unwrap_or(style.radius) }
                                else { style.point_size * 0.5/scale };
                            let d = annotation_svg_path(&item.geometry, radius);
                            let nucleus_path = item.nucleus.as_ref().map(|nucleus| annotation_svg_path(nucleus, radius)).unwrap_or_default();
                            let alpha = style.opacity * if owning_plane { annotation_z_fade(&item, cut, style.slab) } else { 1.0 };
                            let handles = if is_selected && session.annotation_tool.get_untracked() == AnnotationTool::Select {
                                if item.is_ellipse || is_rectangle_annotation(&item) {
                                    item.bounds().map(|[x0,y0,x1,y1]| vec![[x0,y0],[x1,y0],[x1,y1],[x0,y1]]).unwrap_or_default()
                                } else { item.geometry.outlines().into_iter().flatten().collect() }
                            } else { Vec::new() };
                            view! {
                                <g>
                                    <path class="annotation-shape" class:selected=is_selected d=d stroke=stroke.clone()
                                        stroke-width=stroke_width.to_string() fill=fill_color fill-opacity="0.19" fill-rule="evenodd"
                                        opacity=alpha.to_string()/>
                                    <path class="annotation-shape" class:selected=is_selected d=nucleus_path stroke=stroke
                                        stroke-width=stroke_width.to_string() fill="none" opacity=alpha.to_string()/>
                                    {handles.into_iter().map(|point| view! {
                                        <circle class="annotation-handle" cx=point[0].to_string() cy=point[1].to_string() r=(4.0/scale).to_string()/>
                                    }).collect_view()}
                                </g>
                            }
                        }).collect_view()}
                        {sam_areas.into_iter().filter(|area| area.plane == plane).map(|area| {
                            let [x0,y0,x1,y1] = area.bounds;
                            let active = active_sam_area.as_ref() == Some(&area.id);
                            view! { <rect class="sam-work-area" class:active=active x=x0 y=y0
                                width=x1-x0 height=y1-y0/> }
                        }).collect_view()}
                        <path class="sam-preview" d=sam_preview_path fill="#52e38c" fill-opacity="0.22" stroke="#52e38c" stroke-width=(2.0/scale).to_string()/>
                        {sam.boxes.into_iter().filter(|_| sam_visible).map(|prompt| view! {
                            <rect class="sam-box" x=prompt.min_xy[0] y=prompt.min_xy[1]
                                width=(prompt.max_xy[0]-prompt.min_xy[0]).to_string()
                                height=(prompt.max_xy[1]-prompt.min_xy[1]).to_string()/>
                        }).collect_view()}
                        {sam_strokes.into_iter().filter(|_| sam_visible).map(|(path,width,class,color,fill)| view! {
                            <path class=format!("sam-mask-stroke {class}") d=path stroke=color stroke-width=width.to_string() fill=fill fill-opacity="0.22" stroke-linecap="round" stroke-linejoin="round"/>
                        }).collect_view()}
                        {move || sam_brush_cursor.get().map(|point| {
                            let color = match session.annotation_tool.get() {
                                AnnotationTool::SamBrushAdd | AnnotationTool::SamCorrectionAdd => "#52e38c",
                                AnnotationTool::SamBrushSubtract | AnnotationTool::SamCorrectionRemove => "#ff6b78",
                                AnnotationTool::SamCorrectionPick => "#ffd848",
                                AnnotationTool::SamBrushErase => "#dddddd",
                                _ => "transparent",
                            };
                            let radius = session.sam_brush_diameter.get() * 0.5 / scale;
                            view! {
                                <g class="sam-brush-cursor" pointer-events="none">
                                    <circle cx=point[0] cy=point[1] r=radius
                                        fill=color fill-opacity="0.12" stroke="#05070a"
                                        stroke-width=3.0/scale/>
                                    <circle cx=point[0] cy=point[1] r=radius
                                        fill="none" stroke=color stroke-width=1.25/scale/>
                                </g>
                            }
                        })}
                        <path class="proof-paint-preview" d=proof_paint_path stroke="#ffd848"
                            stroke-width=proof_paint_width fill="none" stroke-opacity="0.48"
                            stroke-linecap="round" stroke-linejoin="round" pointer-events="none"/>
                        {move || proof_paint_cursor.get().filter(|_| {
                            session.annotation_tool.get() == AnnotationTool::Select
                                && session.proofread.with(|state| state.tool)
                                    == Some(proofread::ProofTool::Paint)
                        }).map(|point| {
                            let radius = session.proofread.with(|state| state.paint_diameter) * 0.5 / scale;
                            view! {
                                <g class="sam-brush-cursor" pointer-events="none">
                                    <circle cx=point[0] cy=point[1] r=radius fill="#ffd848"
                                        fill-opacity="0.12" stroke="#05070a" stroke-width=3.0/scale/>
                                    <circle cx=point[0] cy=point[1] r=radius fill="none"
                                        stroke="#ffd848" stroke-width=1.25/scale/>
                                </g>
                            }
                        })}
                        {sam.points.into_iter().filter(|_| sam_visible).map(|prompt| view! {
                            <g class="sam-prompt-point" class:positive=prompt.positive class:negative=!prompt.positive>
                                <circle cx=prompt.xy[0] cy=prompt.xy[1] r=(6.0/scale).to_string()/>
                                <text x=prompt.xy[0] y=prompt.xy[1]+3.5/scale font-size=10.0/scale text-anchor="middle">{if prompt.positive { "+" } else { "−" }}</text>
                            </g>
                        }).collect_view()}
                        {proof_seeds.into_iter().map(|(point, side)| view! {
                            <g class="proof-seed" class:seed-a=side == 0 class:seed-b=side == 1 pointer-events="none">
                                <circle cx=point[0] cy=point[1] r=(6.0/scale).to_string() stroke-width=(2.0/scale).to_string()/>
                                <text x=point[0] y=point[1]+3.5/scale font-size=9.0/scale text-anchor="middle">{if side == 0 { "A" } else { "B" }}</text>
                            </g>
                        }).collect_view()}
                        <path class="profile-measurement" d=profile_path stroke="#ffd848" stroke-width="2" fill="none"/>
                        <text class="profile-measurement-label" x=profile_midpoint[0] y=profile_midpoint[1]
                            font-size=12.0/scale text-anchor="middle">{profile_label}</text>
                        <path class="annotation-shape selected" d=draft_path stroke="#ffd848" stroke-width="2" fill="none"/>
                    </svg>
                }.into_any()
            }}
            <details class="pane-menu" on:pointerdown=|ev| ev.stop_propagation() on:wheel=|ev| ev.stop_propagation()>
                <summary title=format!("{} view options", plane.label()) aria-label=format!("{} view options", plane.label())>"…"</summary>
                <div class="pane-menu-popover">
                    <strong>{format!("{} view", plane.label())}</strong>
                    <span>{plane_position}</span>
                    <label title="Keep the shared crosshair fixed while zooming linked planes">
                        <input type="checkbox" prop:checked=move || session.centered_2d_zoom.get()
                            on:change=move |ev| session.centered_2d_zoom.set(event_target_checked(&ev))/>
                        " Zoom around centre"
                    </label>
                </div>
            </details>
            <div class="scale-bar-row">
                {move || scale_bar().map(|(width, label)| view! {
                    <div class="scale-bar" style:width=format!("{width}px")>
                        <span>{label}</span>
                    </div>
                })}
                <span class="plane-position">{plane_position}</span>
            </div>
            <span class="pane-label">{plane.label()}</span>
            <span class="pane-zoom">{move || format!("{:.2}×", session.zoom_2d.get().get(plane))}</span>
        </div>
    }
}

/// Trace every exposed edge in the authoritative raster mask. This preserves concavities,
/// disconnected components, and holes; the old row-hull preview could show pixels that Accept
/// would never publish.
fn sam_mask_svg_path(mask: &SamRleMask) -> Option<String> {
    type Point = (u32, u32);

    let width = mask.width as usize;
    let height = mask.height as usize;
    let pixels = width.checked_mul(height)?;
    if pixels == 0 {
        return None;
    }
    let mut foreground_pixels = vec![false; pixels];
    let mut cursor = 0usize;
    let mut foreground = false;
    for length in &mask.runs {
        let end = cursor.checked_add(*length as usize)?;
        if end > pixels {
            return None;
        }
        if foreground {
            foreground_pixels[cursor..end].fill(true);
        }
        cursor = end;
        foreground = !foreground;
    }
    if cursor != pixels {
        return None;
    }

    let at = |x: usize, y: usize| foreground_pixels[y * width + x];
    let mut edges = HashMap::<Point, Vec<Point>>::new();
    let mut add_edge = |from: Point, to: Point| edges.entry(from).or_default().push(to);
    for y in 0..height {
        for x in 0..width {
            if !at(x, y) {
                continue;
            }
            let x = x as u32;
            let y = y as u32;
            if y == 0 || !at(x as usize, y as usize - 1) {
                add_edge((x, y), (x + 1, y));
            }
            if x + 1 == mask.width || !at(x as usize + 1, y as usize) {
                add_edge((x + 1, y), (x + 1, y + 1));
            }
            if y + 1 == mask.height || !at(x as usize, y as usize + 1) {
                add_edge((x + 1, y + 1), (x, y + 1));
            }
            if x == 0 || !at(x as usize - 1, y as usize) {
                add_edge((x, y + 1), (x, y));
            }
        }
    }

    fn direction(from: Point, to: Point) -> u8 {
        match (to.0 as i64 - from.0 as i64, to.1 as i64 - from.1 as i64) {
            (1, 0) => 0,
            (0, 1) => 1,
            (-1, 0) => 2,
            (0, -1) => 3,
            _ => 4,
        }
    }
    fn turn_rank(incoming: u8, outgoing: u8) -> u8 {
        match (outgoing + 4 - incoming) % 4 {
            1 => 0, // keep diagonally touching components separate by turning right first
            0 => 1,
            3 => 2,
            _ => 3,
        }
    }
    fn scaled(mask: &SamRleMask, point: Point) -> [f64; 2] {
        [
            mask.origin_xy[0] + point.0 as f64 * mask.extent_xy[0] / mask.width as f64,
            mask.origin_xy[1] + point.1 as f64 * mask.extent_xy[1] / mask.height as f64,
        ]
    }

    let mut path = String::new();
    while let Some(start) = edges.keys().next().copied() {
        let mut points = vec![start];
        let mut previous = start;
        let mut current = {
            let next = edges.get_mut(&start)?.pop()?;
            if edges.get(&start).is_some_and(Vec::is_empty) {
                edges.remove(&start);
            }
            next
        };
        let mut guard = 0usize;
        while current != start {
            points.push(current);
            guard += 1;
            if guard > pixels.saturating_mul(4) {
                return None;
            }
            let incoming = direction(previous, current);
            let options = edges.get_mut(&current)?;
            let index = options
                .iter()
                .enumerate()
                .min_by_key(|(_, next)| turn_rank(incoming, direction(current, **next)))?
                .0;
            let next = options.swap_remove(index);
            if options.is_empty() {
                edges.remove(&current);
            }
            previous = current;
            current = next;
        }

        // Pixel staircases remain exact while long horizontal and vertical edges become one line.
        let mut compact = Vec::with_capacity(points.len());
        for point in points {
            while compact.len() >= 2 {
                let a: Point = compact[compact.len() - 2];
                let b: Point = compact[compact.len() - 1];
                if direction(a, b) == direction(b, point) {
                    compact.pop();
                } else {
                    break;
                }
            }
            compact.push(point);
        }
        let first = scaled(mask, compact[0]);
        let _ = write!(path, "M{} {}", first[0], first[1]);
        for point in compact.into_iter().skip(1) {
            let point = scaled(mask, point);
            let _ = write!(path, "L{} {}", point[0], point[1]);
        }
        path.push('Z');
    }
    (!path.is_empty()).then_some(path)
}

/// Compose direct mask edits for the live preview using the same level-zero brush geometry sent
/// to Accept. This makes the visible green mask the object being edited, rather than displaying
/// correction strokes as a second drawing over the model proposal.
fn apply_sam_preview_corrections(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
) -> Option<SamRleMask> {
    if corrections.is_empty() {
        return Some(mask.clone());
    }
    let width = mask.width as usize;
    let height = mask.height as usize;
    let pixels = width.checked_mul(height)?;
    let mut original = Vec::with_capacity(pixels);
    let mut foreground = false;
    for length in &mask.runs {
        let end = original.len().checked_add(*length as usize)?;
        if end > pixels {
            return None;
        }
        original.resize(end, foreground);
        foreground = !foreground;
    }
    if original.len() != pixels {
        return None;
    }
    let mut corrected = original.clone();
    for stroke in corrections {
        if stroke.points.is_empty() {
            continue;
        }
        let radius = if stroke.shape == SamMaskShape::Brush {
            stroke.radius_level_zero.max(0.0)
        } else {
            0.0
        };
        let bounds = stroke.points.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |mut bounds, point| {
                bounds[0] = bounds[0].min(point[0]);
                bounds[1] = bounds[1].min(point[1]);
                bounds[2] = bounds[2].max(point[0]);
                bounds[3] = bounds[3].max(point[1]);
                bounds
            },
        );
        let to_x = |world: f64| {
            ((world - mask.origin_xy[0]) * f64::from(mask.width) / mask.extent_xy[0])
                .floor()
                .clamp(0.0, width as f64) as usize
        };
        let to_y = |world: f64| {
            ((world - mask.origin_xy[1]) * f64::from(mask.height) / mask.extent_xy[1])
                .floor()
                .clamp(0.0, height as f64) as usize
        };
        let x0 = to_x(bounds[0] - radius);
        let y0 = to_y(bounds[1] - radius);
        let x1 = (to_x(bounds[2] + radius) + 1).min(width);
        let y1 = (to_y(bounds[3] + radius) + 1).min(height);
        let brush_pixels = (stroke.shape == SamMaskShape::Brush).then(|| {
            let scale = [
                f64::from(mask.width) / mask.extent_xy[0],
                f64::from(mask.height) / mask.extent_xy[1],
            ];
            blockflow_label_edit::rasterize_brush(
                [mask.width, mask.height],
                &blockflow_label_edit::BrushStroke {
                    points: stroke
                        .points
                        .iter()
                        .map(|point| {
                            [
                                (point[0] - mask.origin_xy[0]) * scale[0],
                                (point[1] - mask.origin_xy[1]) * scale[1],
                            ]
                        })
                        .collect(),
                    diameter: stroke.radius_level_zero * 2.0 * scale[0].min(scale[1]),
                },
            )
            .into_iter()
            .map(|point| (point[0], point[1]))
            .collect::<HashSet<_>>()
        });
        for y in y0..y1 {
            for x in x0..x1 {
                let point = [
                    mask.origin_xy[0]
                        + (x as f64 + 0.5) * mask.extent_xy[0] / f64::from(mask.width),
                    mask.origin_xy[1]
                        + (y as f64 + 0.5) * mask.extent_xy[1] / f64::from(mask.height),
                ];
                let covered = match stroke.shape {
                    SamMaskShape::Brush => brush_pixels
                        .as_ref()
                        .is_some_and(|pixels| pixels.contains(&(x as u32, y as u32))),
                    SamMaskShape::Polygon => ui_point_in_polygon(point, &stroke.points),
                };
                if covered {
                    let index = y * width + x;
                    corrected[index] = match stroke.mode {
                        SamMaskMode::Add => true,
                        SamMaskMode::Subtract => false,
                        SamMaskMode::Erase => original[index],
                    };
                }
            }
        }
    }
    let mut runs = Vec::new();
    let mut current = false;
    let mut length = 0_u32;
    for value in corrected {
        if value == current {
            length = length.checked_add(1)?;
        } else {
            runs.push(length);
            current = value;
            length = 1;
        }
    }
    runs.push(length);
    Some(SamRleMask {
        runs,
        ..mask.clone()
    })
}

/// Exact binary value under a level-zero point. This samples the authoritative RLE and ordered
/// correction geometry, never the colored preview canvas.
fn sam_mask_value_at(
    mask: &SamRleMask,
    corrections: &[SamMaskStroke],
    point: [f64; 2],
) -> Option<bool> {
    if mask.width == 0
        || mask.height == 0
        || mask.extent_xy[0] <= 0.0
        || mask.extent_xy[1] <= 0.0
        || point[0] < mask.origin_xy[0]
        || point[1] < mask.origin_xy[1]
        || point[0] >= mask.origin_xy[0] + mask.extent_xy[0]
        || point[1] >= mask.origin_xy[1] + mask.extent_xy[1]
    {
        return None;
    }
    let x = (((point[0] - mask.origin_xy[0]) * f64::from(mask.width) / mask.extent_xy[0]).floor()
        as u32)
        .min(mask.width - 1);
    let y = (((point[1] - mask.origin_xy[1]) * f64::from(mask.height) / mask.extent_xy[1]).floor()
        as u32)
        .min(mask.height - 1);
    let wanted = u64::from(y) * u64::from(mask.width) + u64::from(x);
    let mut cursor = 0_u64;
    let mut foreground = false;
    let mut original = None;
    for length in &mask.runs {
        let end = cursor.checked_add(u64::from(*length))?;
        if wanted < end {
            original = Some(foreground);
            break;
        }
        cursor = end;
        foreground = !foreground;
    }
    let original = original?;
    let mut value = original;
    for stroke in corrections {
        let covered = match stroke.shape {
            SamMaskShape::Brush => {
                let scale = [
                    f64::from(mask.width) / mask.extent_xy[0],
                    f64::from(mask.height) / mask.extent_xy[1],
                ];
                blockflow_label_edit::rasterize_brush(
                    [mask.width, mask.height],
                    &blockflow_label_edit::BrushStroke {
                        points: stroke
                            .points
                            .iter()
                            .map(|p| {
                                [
                                    (p[0] - mask.origin_xy[0]) * scale[0],
                                    (p[1] - mask.origin_xy[1]) * scale[1],
                                ]
                            })
                            .collect(),
                        diameter: stroke.radius_level_zero * 2.0 * scale[0].min(scale[1]),
                    },
                )
                .contains(&[x, y])
            }
            SamMaskShape::Polygon => ui_point_in_polygon(point, &stroke.points),
        };
        if covered {
            value = match stroke.mode {
                SamMaskMode::Add => true,
                SamMaskMode::Subtract => false,
                SamMaskMode::Erase => original,
            };
        }
    }
    Some(value)
}

/// Paint the authoritative mask pixels directly. Turning the mask into an SVG polygon made the
/// many one-pixel turns visible as unstable corners when the preview changed or was rescaled.
fn draw_sam_mask_preview(canvas: &web_sys::HtmlCanvasElement, mask: &SamRleMask) {
    let width = mask.width as usize;
    let height = mask.height as usize;
    let Some(pixels) = width.checked_mul(height) else {
        return;
    };
    if pixels == 0 {
        return;
    }
    let mut foreground = vec![false; pixels];
    let mut cursor = 0usize;
    let mut value = false;
    for length in &mask.runs {
        let Some(end) = cursor.checked_add(*length as usize) else {
            return;
        };
        if end > pixels {
            return;
        }
        if value {
            foreground[cursor..end].fill(true);
        }
        cursor = end;
        value = !value;
    }
    if cursor != pixels {
        return;
    }

    let mut rgba = vec![0_u8; pixels * 4];
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            if !foreground[index] {
                continue;
            }
            let boundary = x == 0
                || y == 0
                || x + 1 == width
                || y + 1 == height
                || !foreground[index - 1]
                || !foreground[index + 1]
                || !foreground[index - width]
                || !foreground[index + width];
            rgba[index * 4..index * 4 + 4].copy_from_slice(&[
                82,
                227,
                140,
                if boundary { 220 } else { 56 },
            ]);
        }
    }

    canvas.set_width(mask.width);
    canvas.set_height(mask.height);
    let Some(context) = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return;
    };
    if let Ok(image) = web_sys::ImageData::new_with_u8_clamped_array_and_sh(
        wasm_bindgen::Clamped(&rgba),
        mask.width,
        mask.height,
    ) {
        let _ = context.put_image_data(&image, 0.0, 0.0);
    }
}

fn rasterize_sam_mask_tiles(
    strokes: &[SamMaskStroke],
    image_size: [u32; 2],
) -> HashMap<(u32, u32), SamMaskTilePlanes> {
    let mut tiles = HashMap::new();
    if image_size[0] == 0 || image_size[1] == 0 {
        return tiles;
    }
    for stroke in strokes {
        if stroke.points.is_empty() {
            continue;
        }
        let radius = if stroke.shape == SamMaskShape::Brush {
            stroke.radius_level_zero.max(0.5)
        } else {
            0.0
        };
        let brush_pixels = (stroke.shape == SamMaskShape::Brush).then(|| {
            blockflow_label_edit::rasterize_brush(
                image_size,
                &blockflow_label_edit::BrushStroke {
                    points: stroke.points.clone(),
                    diameter: radius * 2.0,
                },
            )
            .into_iter()
            .map(|point| (point[0], point[1]))
            .collect::<HashSet<_>>()
        });
        let bounds = stroke.points.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |mut bounds, point| {
                bounds[0] = bounds[0].min(point[0]);
                bounds[1] = bounds[1].min(point[1]);
                bounds[2] = bounds[2].max(point[0]);
                bounds[3] = bounds[3].max(point[1]);
                bounds
            },
        );
        let min_x = (bounds[0] - radius).floor().max(0.0) as u32;
        let min_y = (bounds[1] - radius).floor().max(0.0) as u32;
        let max_x = (bounds[2] + radius)
            .ceil()
            .max(0.0)
            .min(f64::from(image_size[0])) as u32;
        let max_y = (bounds[3] + radius)
            .ceil()
            .max(0.0)
            .min(f64::from(image_size[1])) as u32;
        if min_x >= max_x || min_y >= max_y {
            continue;
        }
        let first_tile = [min_x / SAM_MASK_TILE_SIDE, min_y / SAM_MASK_TILE_SIDE];
        let last_tile = [
            (max_x - 1) / SAM_MASK_TILE_SIDE,
            (max_y - 1) / SAM_MASK_TILE_SIDE,
        ];
        for tile_y in first_tile[1]..=last_tile[1] {
            for tile_x in first_tile[0]..=last_tile[0] {
                let origin_x = tile_x * SAM_MASK_TILE_SIDE;
                let origin_y = tile_y * SAM_MASK_TILE_SIDE;
                let width = image_size[0]
                    .saturating_sub(origin_x)
                    .min(SAM_MASK_TILE_SIDE);
                let height = image_size[1]
                    .saturating_sub(origin_y)
                    .min(SAM_MASK_TILE_SIDE);
                let bytes = ((u64::from(width) * u64::from(height) + 7) / 8) as usize;
                let planes = tiles
                    .entry((tile_x, tile_y))
                    .or_insert_with(|| SamMaskTilePlanes {
                        foreground: vec![0; bytes],
                        background: vec![0; bytes],
                    });
                let local_min_x = min_x.saturating_sub(origin_x).min(width);
                let local_min_y = min_y.saturating_sub(origin_y).min(height);
                let local_max_x = max_x.saturating_sub(origin_x).min(width);
                let local_max_y = max_y.saturating_sub(origin_y).min(height);
                for local_y in local_min_y..local_max_y {
                    for local_x in local_min_x..local_max_x {
                        let point = [
                            f64::from(origin_x + local_x) + 0.5,
                            f64::from(origin_y + local_y) + 0.5,
                        ];
                        let covered = match stroke.shape {
                            SamMaskShape::Polygon => ui_point_in_polygon(point, &stroke.points),
                            SamMaskShape::Brush => brush_pixels.as_ref().is_some_and(|pixels| {
                                pixels.contains(&(origin_x + local_x, origin_y + local_y))
                            }),
                        };
                        if !covered {
                            continue;
                        }
                        let index = u64::from(local_y) * u64::from(width) + u64::from(local_x);
                        match stroke.mode {
                            SamMaskMode::Add => {
                                set_packed_bit(&mut planes.foreground, index, true);
                                set_packed_bit(&mut planes.background, index, false);
                            }
                            SamMaskMode::Subtract => {
                                set_packed_bit(&mut planes.foreground, index, false);
                                set_packed_bit(&mut planes.background, index, true);
                            }
                            SamMaskMode::Erase => {
                                set_packed_bit(&mut planes.foreground, index, false);
                                set_packed_bit(&mut planes.background, index, false);
                            }
                        }
                    }
                }
            }
        }
    }
    tiles.retain(|_, planes| {
        planes.foreground.iter().any(|byte| *byte != 0)
            || planes.background.iter().any(|byte| *byte != 0)
    });
    tiles
}

fn set_packed_bit(plane: &mut [u8], index: u64, value: bool) {
    let byte = (index / 8) as usize;
    let mask = 1_u8 << (index % 8);
    if value {
        plane[byte] |= mask;
    } else {
        plane[byte] &= !mask;
    }
}

fn sam_prompts_can_preview(prompts: &SamPromptSet) -> bool {
    prompts.points.iter().any(|point| point.positive)
        || !prompts.boxes.is_empty()
        || !prompts.mask_strokes.is_empty()
}

/// Draw one slice pane's plane-specific point set; objects fade over the cut-axis slab.
#[allow(clippy::too_many_arguments)]
/// What one orthogonal pane draws for tracking: trails and selected-track detections.
pub(crate) struct TrackOverlay<'a> {
    pub trails: &'a PaneTrails,
    /// The timepoint shown, and the trail window behind and ahead of it.
    pub now: u32,
    pub window: u32,
    /// Detections of the selected track, by object table.
    pub highlight: Option<(&'a str, &'a HashSet<u64>)>,
}

#[allow(clippy::too_many_arguments)]
fn draw_object_overlay(
    canvas: &web_sys::HtmlCanvasElement,
    layers: &[ObjectUiState],
    viewport: [f64; 2],
    focus: [f64; 3],
    pixels_per_voxel: [f64; 2],
    plane: Plane,
    cut: f64,
    gate: Option<&GateEditorState>,
    tracks: &TrackOverlay<'_>,
) -> HashMap<String, usize> {
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let mut drawn = HashMap::new();
    let pixel_ratio = window().device_pixel_ratio().max(0.5);
    let width = viewport[0].max(1.0);
    let height = viewport[1].max(1.0);
    let backing_width = (width * pixel_ratio).round() as u32;
    let backing_height = (height * pixel_ratio).round() as u32;
    if canvas.width() != backing_width || canvas.height() != backing_height {
        canvas.set_width(backing_width);
        canvas.set_height(backing_height);
    }
    let Some(context) = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return drawn;
    };
    let _ = context.set_transform(pixel_ratio, 0.0, 0.0, pixel_ratio, 0.0, 0.0);
    context.clear_rect(0.0, 0.0, width, height);

    // Trails under the markers, projected onto the pane: each track in its own (label-palette)
    // colour, fading with distance in time; gaps (between or inside tracks) dashed. Divisions
    // (amber diamonds) and merges (magenta squares) mark where a lineage branches.
    if !tracks.trails.segments.is_empty() || !tracks.trails.events.is_empty() {
        let screen = |p: &[f64; 4]| {
            let coordinates = [p[3], p[2], p[1]];
            (
                width * 0.5 + (coordinates[h_axis] - focus[h_axis]) * pixels_per_voxel[0],
                height * 0.5 + (coordinates[v_axis] - focus[v_axis]) * pixels_per_voxel[1],
            )
        };
        let fade = |times: &[f64]| {
            let distance = times
                .iter()
                .map(|time| (time - f64::from(tracks.now)).abs())
                .fold(0.0, f64::max);
            (1.0 - distance / f64::from(tracks.window + 1)).clamp(0.15, 1.0)
        };
        context.set_line_width(1.6);
        for segment in &tracks.trails.segments {
            let [r, g, b] = hashed_color(segment.track);
            context.set_stroke_style_str(&format!("rgb({r},{g},{b})"));
            let dash = js_sys::Array::new();
            if segment.kind == Some(3) {
                dash.push(&JsValue::from_f64(4.0));
                dash.push(&JsValue::from_f64(3.0));
            }
            let _ = context.set_line_dash(&dash);
            for pair in segment.points.windows(2) {
                context.set_global_alpha(fade(&[pair[0][0], pair[1][0]]));
                let (x0, y0) = screen(&pair[0]);
                let (x1, y1) = screen(&pair[1]);
                context.begin_path();
                context.move_to(x0, y0);
                context.line_to(x1, y1);
                context.stroke();
            }
        }
        let _ = context.set_line_dash(&js_sys::Array::new());
        context.set_line_width(1.2);
        context.set_stroke_style_str("white");
        for event in &tracks.trails.events {
            let (x, y) = screen(&event.at);
            let size = 5.0;
            if x + size < 0.0 || y + size < 0.0 || x - size > width || y - size > height {
                continue;
            }
            context.set_global_alpha(fade(&[event.at[0]]));
            context.begin_path();
            if event.kind == 2 {
                context.set_fill_style_str("rgb(255,80,220)");
                context.rect(x - size * 0.8, y - size * 0.8, size * 1.6, size * 1.6);
            } else {
                context.set_fill_style_str("rgb(255,200,40)");
                context.move_to(x, y - size);
                context.line_to(x + size, y);
                context.line_to(x, y + size);
                context.line_to(x - size, y);
                context.close_path();
            }
            context.fill();
            context.stroke();
        }
        context.set_global_alpha(1.0);
    }

    for layer in layers.iter().filter(|layer| layer.visible) {
        let mut layer_drawn = 0usize;
        let selected_row = layer
            .selected
            .as_ref()
            .and_then(|value| value.get("row"))
            .and_then(|value| value.as_u64())
            .map(|value| value as usize);
        let selected_id = selected_object_id(layer);
        let radius = layer.size * 0.5;
        let points = layer.plane_points.get(plane);
        // A table without Z has every object on plane 0: XY shows them all, the side panes
        // show them along the bottom edge without a fade.
        let fades = layer.slab > 0.0 && object_supports_cut(layer.summary.has_z, plane);
        for point in points {
            let gated = gate.is_some_and(|gate| object_point_matches_gate(layer, point, gate));
            if layer.display_mode == ObjectDisplayMode::Toggled && !point.toggled {
                continue;
            }
            if layer.display_mode == ObjectDisplayMode::Gated && !gated {
                continue;
            }
            if !layer.filters.iter().enumerate().all(|(column, filter)| {
                filter.is_none_or(|[lo, hi]| {
                    point
                        .values
                        .get(column)
                        .copied()
                        .flatten()
                        .is_some_and(|value| value >= lo && value <= hi)
                })
            }) {
                continue;
            }
            let coordinates = [point.x, point.y, point.z];
            let fade = if fades {
                (1.0 - (coordinates[cut_axis] - cut).abs() / layer.slab).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let alpha = (layer.opacity * fade).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let x = width * 0.5 + (coordinates[h_axis] - focus[h_axis]) * pixels_per_voxel[0];
            let y = height * 0.5 + (coordinates[v_axis] - focus[v_axis]) * pixels_per_voxel[1];
            if x + radius < 0.0 || y + radius < 0.0 || x - radius > width || y - radius > height {
                continue;
            }
            let categorical = layer
                .categorical
                .then_some(layer.color_by)
                .flatten()
                .and_then(|column| point.values.get(column).copied().flatten())
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map(|value| hashed_color(value as u64));
            let color = categorical
                .or_else(|| {
                    layer
                        .color_by
                        .and_then(|column| {
                            layer
                                .summary
                                .columns
                                .get(column)
                                .and_then(|metadata| metadata.range)
                                .zip(point.values.get(column).copied().flatten())
                        })
                        .map(|([lo, hi], value)| {
                            measurement_color(if hi > lo {
                                (value - lo) / (hi - lo)
                            } else {
                                0.5
                            })
                        })
                })
                .unwrap_or(layer.color);
            let paint = format!("rgb({},{},{})", color[0], color[1], color[2]);
            let in_track = tracks.highlight.is_some_and(|(name, ids)| {
                name == layer.summary.name && point.id.is_some_and(|id| ids.contains(&id))
            });
            if in_track {
                context.set_global_alpha(1.0);
                context.begin_path();
                let _ = context.arc(x, y, radius + 5.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#00e5ff");
                context.set_line_width(2.5);
                context.stroke();
            }
            let selected = selected_row == Some(point.row)
                || selected_id.is_some_and(|id| point.id == Some(id));
            context.set_global_alpha(alpha);
            context.begin_path();
            let _ = context.arc(x, y, radius, 0.0, std::f64::consts::TAU);
            context.set_fill_style_str(&paint);
            context.fill();
            if selected {
                context.set_global_alpha(1.0);
                context.begin_path();
                let _ = context.arc(x, y, radius + 3.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#111");
                context.set_line_width(5.0);
                context.stroke();
                context.begin_path();
                let _ = context.arc(x, y, radius + 3.0, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("white");
                context.set_line_width(2.5);
                context.stroke();
                context.set_global_alpha(alpha);
            }
            if gated {
                context.begin_path();
                let _ = context.arc(x, y, radius + 2.5, 0.0, std::f64::consts::TAU);
                context.set_stroke_style_str("#ffcf4a");
                context.set_line_width(1.5);
                context.stroke();
            }
            layer_drawn += 1;
        }
        drawn.insert(layer.summary.name.clone(), layer_drawn);
    }
    context.set_global_alpha(1.0);
    drawn
}

fn object_point_matches_gate(
    layer: &ObjectUiState,
    point: &ObjectPoint,
    editor: &GateEditorState,
) -> bool {
    if layer.summary.name != editor.object_name {
        return false;
    }
    let value = |name: &str| {
        layer
            .summary
            .columns
            .iter()
            .position(|column| column.name == name)
            .and_then(|index| point.values.get(index).copied().flatten())
    };
    editor.gate.all.iter().all(|clause| match clause {
        GateClause::Range { range } => value(&range.column).is_some_and(|number| {
            number.is_finite()
                && number >= range.min.min(range.max)
                && number <= range.min.max(range.max)
        }),
        GateClause::Polygon { polygon } => value(&polygon.x)
            .zip(value(&polygon.y))
            .is_some_and(|point| ui_point_in_polygon([point.0, point.1], &polygon.vertices)),
        // Points are already queried for the current timepoint; a frame clause cannot exclude
        // any of them.
        GateClause::Frame { .. } => true,
        // A track statistic needs the whole track, which only the server holds; "Gated" display
        // mode is filtered by the server, so the local highlight does not exclude here.
        GateClause::Track { .. } => true,
    })
}

fn ui_point_in_polygon(point: [f64; 2], vertices: &[[f64; 2]]) -> bool {
    if vertices.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = vertices.len() - 1;
    for current in 0..vertices.len() {
        let a = vertices[current];
        let b = vertices[previous];
        if (a[1] > point[1]) != (b[1] > point[1])
            && point[0] < (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

fn current_polygon_vertices(editor: &GateEditorState) -> Vec<[f64; 2]> {
    let Some(y) = editor.y.as_deref() else {
        return Vec::new();
    };
    editor
        .gate
        .all
        .iter()
        .find_map(|clause| match clause {
            GateClause::Polygon { polygon } if polygon.x == editor.x && polygon.y.as_str() == y => {
                Some(polygon.vertices.clone())
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn gate_pointer_value(
    ev: &web_sys::PointerEvent,
    x_range: [f64; 2],
    y_range: [f64; 2],
) -> Option<[f64; 2]> {
    let element = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let rect = element.get_bounding_client_rect();
    let screen_x = (ev.client_x() as f64 - rect.left()) / rect.width();
    let screen_y = (ev.client_y() as f64 - rect.top()) / rect.height();
    // Data occupies x=10..590 and y=10..290 in the 600 × 300 overlay. Applying the
    // same inset here keeps new vertices directly beneath the pointer at every pane size.
    let x = ((screen_x - 1.0 / 60.0) / (58.0 / 60.0)).clamp(0.0, 1.0);
    let y = (1.0 - (screen_y - 1.0 / 30.0) / (28.0 / 30.0)).clamp(0.0, 1.0);
    Some([
        x_range[0] + x * (x_range[1] - x_range[0]),
        y_range[0] + y * (y_range[1] - y_range[0]),
    ])
}

fn gateable_columns(layer: &ObjectUiState, tracking: &[TrackingSummary]) -> Vec<String> {
    layer
        .summary
        .columns
        .iter()
        .filter(|column| {
            column.numeric && !is_identity_column(&column.name, &layer.summary, tracking)
        })
        .map(|column| column.name.clone())
        .collect()
}

#[component]
fn GateScatterCanvas(
    response: Option<GatePlotResponse>,
    x_range: [f64; 2],
    y_range: [f64; 2],
    object_name: String,
    lut: MeasurementLut,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    Effect::new(move |_| {
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let rect = canvas.get_bounding_client_rect();
        let scale = window().device_pixel_ratio().max(0.5);
        let width = rect.width().max(1.0);
        let height = rect.height().max(1.0);
        canvas.set_width((width * scale) as u32);
        canvas.set_height((height * scale) as u32);
        let Some(context) = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|value| value.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
        else {
            return;
        };
        let _ = context.scale(scale, scale);
        context.set_fill_style_str("#090b12");
        context.fill_rect(0.0, 0.0, width, height);
        let Some(response) = response.as_ref() else {
            return;
        };
        let selected_id = session
            .object_layers
            .get()
            .into_iter()
            .find(|layer| layer.summary.name == object_name)
            .and_then(|layer| selected_object_id(&layer));
        // Match the ten-unit inset in the 600 × 300 SVG overlay at every pane size.
        let pad_x = width / 60.0;
        let pad_y = height / 30.0;
        let draw_width = (width - pad_x * 2.0).max(1.0);
        let draw_height = (height - pad_y * 2.0).max(1.0);
        if let Some([columns, rows]) = response.density_size {
            let maximum = response.density.iter().copied().max().unwrap_or(1).max(1) as f64;
            for (index, count) in response
                .density
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, count)| *count > 0)
            {
                let x = index % columns;
                let y = index / columns;
                let opacity = (1.0 + count as f64).ln() / (1.0 + maximum).ln();
                let density_alpha = if response.color_range.is_some() {
                    0.16
                } else {
                    0.72
                };
                context
                    .set_fill_style_str(&format!("rgba(54,156,255,{})", opacity * density_alpha));
                context.fill_rect(
                    pad_x + x as f64 * draw_width / columns as f64,
                    pad_y + (rows - 1 - y) as f64 * draw_height / rows as f64,
                    draw_width / columns as f64 + 0.5,
                    draw_height / rows as f64 + 0.5,
                );
            }
        }
        for point in &response.points {
            let x = pad_x + (point.x - x_range[0]) / (x_range[1] - x_range[0]) * draw_width;
            let y =
                height - pad_y - (point.y - y_range[0]) / (y_range[1] - y_range[0]) * draw_height;
            context.begin_path();
            let _ = context.arc(x, y, 2.0, 0.0, std::f64::consts::TAU);
            let color = response
                .color_range
                .zip(point.color_value)
                .map(|([lo, hi], value)| measurement_lut_color(lut, (value - lo) / (hi - lo)));
            let paint = color
                .map(|[r, g, b]| format!("rgb({r},{g},{b})"))
                .unwrap_or_else(|| {
                    if point.gated {
                        "#ffcf4a"
                    } else {
                        "rgba(154,164,185,.48)"
                    }
                    .into()
                });
            context.set_fill_style_str(&paint);
            context.fill();
            if selected_id == Some(point.id) {
                context.set_stroke_style_str("#fff");
                context.set_line_width(2.0);
                context.stroke();
            }
        }
    });
    view! { <canvas class="gate-scatter-canvas" node_ref=canvas_ref></canvas> }
}

fn select_nearest_gate_point(
    session: Session,
    event: &web_sys::MouseEvent,
    response: &GatePlotResponse,
    object_name: &str,
    x_range: [f64; 2],
    y_range: [f64; 2],
) {
    let Some(target) = event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    else {
        return;
    };
    let rect = target.get_bounding_client_rect();
    let width = rect.width().max(1.0);
    let height = rect.height().max(1.0);
    let pad_x = width / 60.0;
    let pad_y = height / 30.0;
    let at = [
        event.client_x() as f64 - rect.left(),
        event.client_y() as f64 - rect.top(),
    ];
    let mut closest = None;
    let mut distance = 49.0;
    for point in &response.points {
        let x = pad_x + (point.x - x_range[0]) / (x_range[1] - x_range[0]) * (width - pad_x * 2.0);
        let y = height
            - pad_y
            - (point.y - y_range[0]) / (y_range[1] - y_range[0]) * (height - pad_y * 2.0);
        let candidate = (x - at[0]).powi(2) + (y - at[1]).powi(2);
        if candidate < distance {
            distance = candidate;
            closest = Some(point);
        }
    }
    if let Some(point) = closest {
        session.select_and_centre_object(object_name.to_owned(), point.id, point.centroid);
    }
}

#[component]
fn GatePanel() -> impl IntoView {
    let session = expect_context::<Session>();
    let tool = RwSignal::new("rectangle".to_string());
    let polygon_draft = session.gate_polygon_draft;
    let drag_start = StoredValue::new(None::<[f64; 2]>);
    let drag_moved = StoredValue::new(false);
    let gate_additive = StoredValue::new(false);
    let vertex_drag = StoredValue::new(None::<usize>);
    let range_drag = StoredValue::new(None::<usize>);
    view! {
        <section class="pane gate-pane">
            {move || {
                let tracking = session.tracking.get();
                let gateable = session.object_layers.get().into_iter()
                    .filter(|layer| !gateable_columns(layer, &tracking).is_empty())
                    .map(|layer| layer.summary.name)
                    .collect::<Vec<_>>();
                session.gate_editor.get().map(|editor| {
                let columns = session.object_layers.get().into_iter().find(|layer| layer.summary.name == editor.object_name)
                    .map(|layer| gateable_columns(&layer, &tracking)).unwrap_or_default();
                let display_mode = session.object_layers.get().into_iter().find(|layer| layer.summary.name == editor.object_name)
                    .map(|layer|match layer.display_mode { ObjectDisplayMode::All=>"All", ObjectDisplayMode::Toggled=>"Toggled", ObjectDisplayMode::Gated=>"Gated" }).unwrap_or("All");
                let response = editor.response.clone();
                let replace_label = response.as_ref().map(|response|format!("Set toggled = gate ({})",response.matching)).unwrap_or_else(||"Set toggled = gate".into());
                let clauses = editor.gate.all.iter().enumerate().map(|(index,clause)|{
                    let description=match clause { GateClause::Range{range}=>format!("{}: {} to {}",range.column,range.min,range.max), GateClause::Polygon{polygon}=>format!("{} × {}: {}-vertex polygon",polygon.x,polygon.y,polygon.vertices.len()), GateClause::Frame{frame}=>format!("timepoint {} only",frame.t), GateClause::Track{track}=>format!("track {} of {}: {} to {}",track.stat,if track.stat=="length"{"detections"}else{track.column.as_str()},track.min,track.max) };
                    view!{<span class="gate-clause">{description}<button title="Remove gate clause" on:click=move|_|session.remove_gate_clause(index)>"×"</button></span>}
                }).collect_view();
                let x_range = response.as_ref().map(|response| response.x_range).unwrap_or([0.0, 1.0]);
                let y_range = response.as_ref().and_then(|response| response.y_range).unwrap_or([0.0, 1.0]);
                let current_range = editor.gate.all.iter().find_map(|clause| match clause { GateClause::Range { range } if range.column == editor.x => Some([range.min, range.max]), _ => None }).unwrap_or(x_range);
                let plot = if editor.kind == GatePlotKind::Histogram {
                    let max_count = response.as_ref().and_then(|response| response.histogram.iter().map(|bin| bin.count).max()).unwrap_or(1).max(1) as f64;
                    let bars = response.as_ref().map(|response| response.histogram.iter().enumerate().map(|(index, bin)| {
                        let count = bin.count as f64;
                        let x = index as f64 * 600.0 / response.histogram.len() as f64;
                        let width = 600.0 / response.histogram.len() as f64;
                        let height = count / max_count * 280.0;
                        view! { <rect x=x y=290.0-height width=width.max(1.0) height=height class="gate-histogram-bar"/> }
                    }).collect_view()).unwrap_or_default();
                    let range_x = |value: f64| 10.0 + (value - x_range[0]) / (x_range[1] - x_range[0]) * 580.0;
                    let axis_span = x_range[1] - x_range[0];
                    let axis_ticks = (0..=4).map(|index| {
                        let fraction = index as f64 / 4.0;
                        let value = x_range[0] + fraction * axis_span;
                        view! {
                            <span class="gate-axis-tick" style=format!("left:{}%", fraction * 100.0)>
                                {format_gate_axis_value(value, axis_span)}
                            </span>
                        }
                    }).collect_view();
                    view! { <div class="gate-plot"><svg class="gate-histogram" viewBox="0 0 600 300" preserveAspectRatio="none"
                        on:pointerdown=move|ev|{if let Some([value,_])=gate_pointer_value(&ev,x_range,[0.0,1.0]){gate_additive.set_value(ev.shift_key());let end=if(value-current_range[0]).abs()<=(value-current_range[1]).abs(){0}else{1};range_drag.set_value(Some(end));session.set_range_gate(end,value,gate_additive.get_value());if let Some(target)=ev.current_target().and_then(|value|value.dyn_into::<web_sys::Element>().ok()){let _=target.set_pointer_capture(ev.pointer_id());}}}
                        on:pointermove=move|ev|{if let(Some(end),Some([value,_]))=(range_drag.get_value(),gate_pointer_value(&ev,x_range,[0.0,1.0])){session.set_range_gate(end,value,gate_additive.get_value())}}
                        on:pointerup=move|_|range_drag.set_value(None)
                        on:pointercancel=move|_|range_drag.set_value(None)>
                        {bars}
                        <rect x=range_x(current_range[0]) y="0" width=(range_x(current_range[1])-range_x(current_range[0])).abs() height="300" class="gate-range-selection"/>
                        <line x1=range_x(current_range[0]) x2=range_x(current_range[0]) y1="0" y2="300" class="gate-range-handle"/>
                        <line x1=range_x(current_range[1]) x2=range_x(current_range[1]) y1="0" y2="300" class="gate-range-handle"/>
                        </svg>
                        <div class="gate-axis" aria-label=format!("{} axis from {} to {}", editor.x, x_range[0], x_range[1])>
                            {axis_ticks}
                        </div>
                        <div class="gate-range-inputs"><input type="number" step="any" prop:value=current_range[0].to_string() on:change=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.set_range_gate(0,value,true)}/><span>"to"</span><input type="number" step="any" prop:value=current_range[1].to_string() on:change=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.set_range_gate(1,value,true)}/></div>
                    </div> }.into_any()
                } else {
                    let object_name = editor.object_name.clone();
                    let click_object_name = object_name.clone();
                    let canvas_response = response.clone();
                    let click_response = response.clone();
                    let gate_vertices = current_polygon_vertices(&editor);
                    let gate_path = (!gate_vertices.is_empty()).then(|| gate_vertices.iter().map(|point| format!("{},{}",10.0+(point[0]-x_range[0])/(x_range[1]-x_range[0])*580.0,290.0-(point[1]-y_range[0])/(y_range[1]-y_range[0])*280.0)).collect::<Vec<_>>().join(" "));
                    let gate_handles = gate_vertices.iter().enumerate().map(|(index,point)|{
                        let x=10.0+(point[0]-x_range[0])/(x_range[1]-x_range[0])*580.0;
                        let y=290.0-(point[1]-y_range[0])/(y_range[1]-y_range[0])*280.0;
                        view!{<button class="gate-vertex-handle" style=format!("left:{}%;top:{}%",x/6.0,y/3.0) aria-label="Move gate corner"
                            on:click=move|ev|ev.stop_propagation()
                            on:pointerdown=move|ev|{ev.stop_propagation();vertex_drag.set_value(Some(index));if let Some(target)=ev.current_target().and_then(|target|target.dyn_into::<web_sys::Element>().ok()){let _=target.set_pointer_capture(ev.pointer_id());}}/>}
                    }).collect_view();
                    view! { <div class="gate-plot">
                        <div class="gate-tools"><button class:active=move||tool.get()=="rectangle" on:click=move|_|{tool.set("rectangle".into());polygon_draft.set(Vec::new())}>"Rectangle"</button><button class:active=move||tool.get()=="polygon" on:click=move|_|{tool.set("polygon".into());polygon_draft.set(Vec::new())}>"Polygon"</button><button disabled=move||polygon_draft.get().len()<3 on:click=move|_|{session.set_polygon_gate(polygon_draft.get_untracked(),gate_additive.get_value());polygon_draft.set(Vec::new())}>"Finish polygon"</button></div>
                        <div class="gate-scatter-stack"
                            on:click=move |ev| if tool.get_untracked() == "rectangle" && !drag_moved.get_value() {
                                if let Some(response) = click_response.as_ref() {
                                    select_nearest_gate_point(session, &ev, response, &click_object_name, x_range, y_range);
                                }
                            }
                            on:pointerdown=move|ev|if tool.get_untracked()=="rectangle"{gate_additive.set_value(ev.shift_key());drag_moved.set_value(false);drag_start.set_value(gate_pointer_value(&ev,x_range,y_range))}else if let Some(point)=gate_pointer_value(&ev,x_range,y_range){if polygon_draft.get_untracked().is_empty(){gate_additive.set_value(ev.shift_key())}polygon_draft.update(|vertices|vertices.push(point))}
                            on:pointermove=move|ev|if let(Some(index),Some(point))=(vertex_drag.get_value(),gate_pointer_value(&ev,x_range,y_range)){let mut vertices=session.gate_editor.get_untracked().map(|editor|current_polygon_vertices(&editor)).unwrap_or_default();if let Some(vertex)=vertices.get_mut(index){*vertex=point;session.set_polygon_gate(vertices,true)}}else if let(Some(start),Some(point))=(drag_start.get_value(),gate_pointer_value(&ev,x_range,y_range)){if start!=point{drag_moved.set_value(true)}}
                            on:pointerup=move|ev|if vertex_drag.get_value().is_some(){vertex_drag.set_value(None)}else if tool.get_untracked()=="rectangle"{if let(Some(start),Some(end))=(drag_start.get_value(),gate_pointer_value(&ev,x_range,y_range)){if drag_moved.get_value(){session.set_polygon_gate(vec![[start[0],start[1]],[end[0],start[1]],[end[0],end[1]],[start[0],end[1]]],gate_additive.get_value())}}drag_start.set_value(None)}
                            on:pointercancel=move|_|{vertex_drag.set_value(None);drag_start.set_value(None)}>
                        <GateScatterCanvas response=canvas_response x_range=x_range y_range=y_range object_name=editor.object_name.clone() lut=editor.lut/>
                        <svg class="gate-scatter-overlay" viewBox="0 0 600 300" preserveAspectRatio="none">
                            {gate_path.map(|points|view!{<polygon points=points class="gate-boundary"/>})}
                            {move||{let points=polygon_draft.get().iter().map(|point|format!("{},{}",10.0+(point[0]-x_range[0])/(x_range[1]-x_range[0])*580.0,290.0-(point[1]-y_range[0])/(y_range[1]-y_range[0])*280.0)).collect::<Vec<_>>().join(" ");view!{<polyline points=points class="gate-boundary draft"/>}}}
                        </svg>
                        {gate_handles}
                        </div>
                        {response.as_ref().and_then(|response| response.color_range).map(|[lo, hi]| view! {
                            <div class="gate-color-scale" title="Point color range for the selected measurement">
                                <span>{format!("{lo:.3}")}</span>
                                <i style:background=measurement_lut_gradient(editor.lut)></i>
                                <span>{format!("{hi:.3}")}</span>
                            </div>
                        })}
                    </div> }.into_any()
                };
                view! { <div class="gate-editor">
                    <header><div><h3>{format!("Gate · {}",editor.object_name)}</h3>{response.as_ref().map(|response|view!{<span>{format!("{} of {} gated · {} missing · Show {display_mode}",response.matching,response.total,response.missing)}</span>})}</div><button title="Close gate editor" on:click=move|_|session.close_gate_editor()>"×"</button></header>
                    <div class="gate-controls"><label>"Objects"<select on:change=move|ev|session.open_gate_editor(event_target_value(&ev))>{gateable.iter().map(|name|view!{<option value=name.clone() prop:selected=*name==editor.object_name>{name.clone()}</option>}).collect_view()}</select></label><label>"Plot"<select on:change=move|ev|session.set_gate_kind(if event_target_value(&ev)=="scatter"{GatePlotKind::Scatter}else{GatePlotKind::Histogram})><option value="histogram" prop:selected=editor.kind==GatePlotKind::Histogram>"1D histogram"</option><option value="scatter" prop:selected=editor.kind==GatePlotKind::Scatter>"2D scatter"</option></select></label><label>"X"<select on:change=move|ev|session.set_gate_axis(0,event_target_value(&ev))>{columns.iter().map(|column|view!{<option value=column.clone() prop:selected=*column==editor.x>{column.clone()}</option>}).collect_view()}</select></label><Show when=move||editor.kind==GatePlotKind::Scatter><label>"Y"<select on:change=move|ev|session.set_gate_axis(1,event_target_value(&ev))>{columns.iter().map(|column|view!{<option value=column.clone() prop:selected=editor.y.as_ref()==Some(column)>{column.clone()}</option>}).collect_view()}</select></label><label>"Color"<select on:change=move|ev|session.set_gate_color(event_target_value(&ev))><option value="" prop:selected=editor.color.is_none()>"fixed"</option>{columns.iter().map(|column|view!{<option value=column.clone() prop:selected=editor.color.as_ref()==Some(column)>{column.clone()}</option>}).collect_view()}</select></label><label>"LUT"<select disabled=editor.color.is_none() on:change=move|ev|session.set_gate_lut(MeasurementLut::from_id(&event_target_value(&ev)))><option value="viridis" prop:selected=editor.lut==MeasurementLut::Viridis>"Viridis · CVD"</option><option value="cividis" prop:selected=editor.lut==MeasurementLut::Cividis>"Cividis · CVD"</option><option value="magma" prop:selected=editor.lut==MeasurementLut::Magma>"Magma"</option><option value="blue-orange" prop:selected=editor.lut==MeasurementLut::BlueOrange>"Blue–orange · CVD"</option><option value="grayscale" prop:selected=editor.lut==MeasurementLut::Grayscale>"Black–white"</option></select></label></Show></div>
                    <div class="gate-mode-hint">"Drawing replaces the current gate. Hold Shift while starting to add a clause; all clauses must match."</div>
                    <div class="gate-clauses">{clauses}</div>
                    <GateScopeControls object_name=editor.object_name.clone()/>
                    {plot}
                    <Show when=move||editor.loading><div class="gate-loading">"Evaluating gate…"</div></Show>
                    {editor.error.map(|error|view!{<div class="error">{error}</div>})}
                    <div class="gate-actions"><button class="accent-button" disabled=editor.gate.all.is_empty() on:click=move|_|session.apply_gate_to_review(GateReviewOperation::Replace)>{replace_label}</button><button class="plain-button" disabled=editor.gate.all.is_empty() on:click=move|_|session.apply_gate_to_review(GateReviewOperation::Include)>"Include gated"</button><button class="plain-button" disabled=editor.gate.all.is_empty() on:click=move|_|session.apply_gate_to_review(GateReviewOperation::Exclude)>"Exclude gated"</button></div>
                </div> }.into_any()
            }).unwrap_or_else(|| view! {
                <div class="gate-editor gate-empty">
                    <header><div><h3>"Gate measurements"</h3><span>"Choose an object table to begin."</span></div></header>
                    <label>"Objects" <select on:change=move |event| {
                        let name = event_target_value(&event);
                        if !name.is_empty() { session.open_gate_editor(name); }
                    }><option value="">"Select objects…"</option>{gateable.into_iter().map(|name| view! { <option value=name.clone()>{name.clone()}</option> }).collect_view()}</select></label>
                    <Show when=move || session.object_layers.get().is_empty()><div class="hint">"This dataset has no object measurements."</div></Show>
                </div>
            }.into_any())}}
        </section>
    }
}

#[component]
fn VolumePane() -> impl IntoView {
    let session = expect_context::<Session>();
    let hidden = move || !session.view_mode.get().shows_volume();
    let last = StoredValue::new(None::<(i32, i32)>);
    let on_down = move |ev: web_sys::PointerEvent| {
        last.set_value(Some((ev.client_x(), ev.client_y())));
        if let Some(target) = ev
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some((lx, ly)) = last.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            return;
        }
        let (x, y) = (ev.client_x(), ev.client_y());
        last.set_value(Some((x, y)));
        session.orbit_by(x - lx, y - ly);
    };
    let on_up = move |_: web_sys::PointerEvent| last.set_value(None);
    let on_wheel = move |ev: web_sys::WheelEvent| {
        ev.prevent_default();
        // Camera zoom scales eye distance: smaller values bring the volume closer.
        session.zoom_by(if ev.delta_y() < 0.0 { 1.0 / 1.1 } else { 1.1 });
    };
    view! {
        <div
            class="pane volume"
            class:movie-framing=move || session.movie.get().is_some()
            class:hidden-pane=hidden
            node_ref=session.volume_pane
            on:pointerdown=on_down
            on:pointermove=on_move
            on:pointerup=on_up
            on:pointercancel=on_up
            on:wheel=on_wheel
        >
            <canvas class="pane-canvas" node_ref=session.volume_canvas hidden=move || session.renderer.get() != Renderer::Browser || session.volume_unrenderable.get().is_some()></canvas>
            {move || match (session.renderer.get(), session.volume_png.get()) {
                _ if session.volume_unrenderable.get().is_some() => view! {
                    <div class="pane-empty pane-unrenderable">
                        <div class="error">{session.volume_unrenderable.get().unwrap_or_default()}</div>
                        {session.dataset.get().map(|dataset| view! { <BuildPyramidAction dataset=dataset/> })}
                    </div>
                }.into_any(),
                (Renderer::Server, Some(src)) => view! { <img class="pane-image" src=src alt="volume" draggable="false"/> }.into_any(),
                (Renderer::Server, None) => view! { <div class="pane-empty">"waiting for the volume frame…"</div> }.into_any(),
                (Renderer::Browser, _) => view! { <span></span> }.into_any(),
            }}
            {move || session.movie.get().map(|movie| view! {
                <svg class="movie-frame-boundary"
                    viewBox=format!("0 0 {} {}", movie.default_render.width, movie.default_render.height)
                    preserveAspectRatio="xMidYMid meet" aria-hidden="true">
                    <rect x="1" y="1"
                        width=movie.default_render.width.saturating_sub(2)
                        height=movie.default_render.height.saturating_sub(2)/>
                </svg>
            })}
            {move || session.movie_frame_scene.get().map(|scene| view! {
                <div class="movie-preview-overlays">
                    {scene.overlays.title.map(|title|view!{<strong class="movie-preview-title">{title}</strong>})}
                    {scene.overlays.timestamp.then(||view!{<span class="movie-preview-time">{format!("T {} · {:.2} s",scene.timepoint,session.movie_time.get())}</span>})}
                    {scene.overlays.scale_bar.then(||view!{<span class="movie-preview-scale-note">"Scale bar is calibrated in export"</span>})}
                </div>
            })}
            {move || {
                let masks = session.sam_propagation_masks.get();
                let status = session.sam_propagation.get();
                let shape = session.voxel_shape.get().unwrap_or([1; 3]);
                if masks.is_empty() || status.is_none() {
                    return view! { <span></span> }.into_any();
                }
                let status = status.unwrap();
                let width = f64::from(shape[0].max(1));
                let height = f64::from(shape[1].max(1));
                let shift_x = width * 0.10;
                let shift_y = height * 0.07;
                let z_span = status.z_end.saturating_sub(status.z_start).max(1) as f64;
                let paths = masks
                    .into_iter()
                    .filter_map(|(_, z, mask)| {
                        let d = sam_mask_svg_path(&mask)?;
                        let depth = f64::from(z.saturating_sub(status.z_start)) / z_span - 0.5;
                        let transform = format!(
                            "translate({} {})",
                            depth * shift_x * 2.0,
                            -depth * shift_y * 2.0
                        );
                        Some(view! {
                            <path d=d transform=transform fill="#52e38c" fill-opacity="0.16"
                                stroke="#74ffac" stroke-opacity="0.72" stroke-width=(width.max(height)/700.0).max(0.5)/>
                        })
                    })
                    .collect_view();
                view! {
                    <div class="sam-volume-preview" title="Temporary volume-wide SAM propagation preview">
                        <svg viewBox=format!("{} {} {} {}", -shift_x, -shift_y, width + shift_x * 2.0, height + shift_y * 2.0)
                            preserveAspectRatio="xMidYMid meet">
                            {paths}
                        </svg>
                        <span>{format!("SAM preview · {}/{} slices", status.available_z.len(), status.total)}</span>
                    </div>
                }.into_any()
            }}
            <details class="pane-menu" on:pointerdown=|ev| ev.stop_propagation() on:wheel=|ev| ev.stop_propagation()>
                <summary title="3D view options" aria-label="3D view options">"…"</summary>
                <div class="pane-menu-popover">
                    <strong>"3D view"</strong>
                    <label title="Show intensity image volumes while retaining segmentation and object overlays">
                        <input type="checkbox" prop:checked=move || session.image_volume_visible.get()
                            on:change=move |ev| {
                                session.image_volume_visible.set(event_target_checked(&ev));
                                session.object_marker_cache.set_value(None);
                                session.request_volume();
                            }/>
                        " Show image volumes"
                    </label>
                    <label class="volume-depth-control"
                        title="How far rays see into the volume before accumulated opacity hides deeper voxels. Larger values see deeper.">
                        <span>"Ray depth"</span>
                        <input
                            aria-label="3D ray depth"
                            type="range"
                            min="-1.30103"
                            max="2"
                            step="0.01"
                            prop:value=move || slider_from_depth_scale(session.depth_scale.get()).to_string()
                            on:input=move |ev| {
                                if let Ok(position) = event_target_value(&ev).parse::<f32>() {
                                    session.set_depth_scale(depth_scale_from_slider(position));
                                }
                            }
                        />
                    </label>
                </div>
            </details>
            <span class="pane-label">"3D"</span>
            <CubePane/>
        </div>
    }
}

/// The orientation box: the volume to its true proportions, the three crosshair planes, and
/// a drag on a plane that scrubs its axis.
#[component]
fn CubePane() -> impl IntoView {
    let session = expect_context::<Session>();
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let hover = RwSignal::new(None::<usize>);
    let drag = StoredValue::new(None::<(usize, f32, (f32, f32))>);

    let view_for = move |canvas: &web_sys::HtmlCanvasElement| {
        let shape = session.voxel_shape.get_untracked().unwrap_or([1; 3]);
        let rect = canvas.get_bounding_client_rect();
        CubeView::new(
            [shape[0] as f32, shape[1] as f32, shape[2] as f32],
            (rect.width() as f32, rect.height() as f32),
        )
    };
    let cut_fractions = move || {
        let shape = session.voxel_shape.get_untracked().unwrap_or([1; 3]);
        let c = session.crosshair.get_untracked();
        [0, 1, 2].map(|axis| (c[axis] as f32 + 0.5) / shape[axis].max(1) as f32)
    };
    let pointer = move |ev: &web_sys::MouseEvent| -> Option<(f32, f32)> {
        let target = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
        let rect = target.get_bounding_client_rect();
        Some((
            (ev.client_x() as f64 - rect.left()) as f32,
            (ev.client_y() as f64 - rect.top()) as f32,
        ))
    };

    // Redraw whenever the crosshair, shape or hover changes.
    Effect::new(move |_| {
        let _ = (
            session.crosshair.get(),
            session.voxel_shape.get(),
            hover.get(),
            session.view_mode.get(),
            session.volume_png.get(),
        );
        let Some(canvas) = canvas_ref.get() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        draw_cube(
            &canvas,
            &view_for(&canvas),
            cut_fractions(),
            hover.get_untracked(),
            drag.get_value().map(|d| d.0),
        );
    });

    let on_down = move |ev: web_sys::PointerEvent| {
        let Some(canvas) = canvas_ref.get_untracked() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let Some(at) = pointer(&ev) else { return };
        let view = view_for(&canvas);
        let cut = cut_fractions();
        if let Some(axis) = view.pick(cut, at) {
            drag.set_value(Some((axis, cut[axis], at)));
            hover.set(Some(axis));
            let _ = canvas.set_pointer_capture(ev.pointer_id());
        }
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some(canvas) = canvas_ref.get_untracked() else {
            return;
        };
        let canvas: web_sys::HtmlCanvasElement = canvas.clone();
        let Some(at) = pointer(&ev) else { return };
        let view = view_for(&canvas);
        match drag.get_value() {
            Some((axis, start, from)) => {
                if let Some(fraction) =
                    view.drag_fraction(axis, start, (at.0 - from.0, at.1 - from.1))
                {
                    let shape = session.voxel_shape.get_untracked().unwrap_or([1; 3]);
                    let mut next = session.crosshair.get_untracked();
                    next[axis] = ((fraction * shape[axis] as f32).floor() as u32)
                        .min(shape[axis].saturating_sub(1));
                    session.move_crosshair(next);
                }
            }
            None => {
                let picked = view.pick(cut_fractions(), at);
                if picked != hover.get_untracked() {
                    hover.set(picked);
                }
                let _ = canvas.set_attribute(
                    "style",
                    if picked.is_some() {
                        "cursor: grab"
                    } else {
                        "cursor: default"
                    },
                );
            }
        }
    };
    let on_up = move |_: web_sys::PointerEvent| {
        drag.set_value(None);
        hover.update(|h| *h = h.take());
    };
    view! {
        <div class="cube-inset" title="Where the three slices cut the volume; drag a plane to scrub its axis" on:pointerdown=|ev| ev.stop_propagation() on:wheel=|ev| ev.stop_propagation()>
            <canvas class="pane-canvas" node_ref=canvas_ref on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up on:pointercancel=on_up on:pointerleave=move |_| { if drag.get_value().is_none() { hover.set(None) } }></canvas>
        </div>
    }
}

fn draw_cube(
    canvas: &web_sys::HtmlCanvasElement,
    view: &CubeView,
    cut: [f32; 3],
    hover: Option<usize>,
    dragging: Option<usize>,
) {
    let rect = canvas.get_bounding_client_rect();
    let scale = window().device_pixel_ratio().max(0.5);
    let (w, h) = (rect.width().max(1.0), rect.height().max(1.0));
    canvas.set_width((w * scale) as u32);
    canvas.set_height((h * scale) as u32);
    let Some(context) = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|c| c.dyn_into::<web_sys::CanvasRenderingContext2d>().ok())
    else {
        return;
    };
    let _ = context.scale(scale, scale);
    context.set_fill_style_str("#0d0d1a");
    context.fill_rect(0.0, 0.0, w, h);

    // Planes back to front, then the wireframe on top.
    let mut order: Vec<(f32, usize)> = (0..3)
        .map(|axis| {
            let mut centre = [0.0; 3];
            centre[axis] = view.cut_coord(axis, cut[axis]);
            (view.depth_of(centre), axis)
        })
        .collect();
    order.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let colours = ["233, 69, 96", "84, 200, 120", "80, 140, 255"];
    for (_, axis) in order {
        let active = hover == Some(axis) || dragging == Some(axis);
        let alpha = if active { 0.42 } else { 0.20 };
        let quad = view.plane_quad(axis, cut[axis]);
        context.begin_path();
        context.move_to(quad[0].0 as f64, quad[0].1 as f64);
        for point in &quad[1..] {
            context.line_to(point.0 as f64, point.1 as f64);
        }
        context.close_path();
        context.set_fill_style_str(&format!("rgba({}, {alpha})", colours[axis]));
        context.fill();
        context.set_stroke_style_str(&format!(
            "rgba({}, {})",
            colours[axis],
            if active { 1.0 } else { 0.7 }
        ));
        context.set_line_width(if active { 1.5 } else { 1.0 });
        context.stroke();
    }
    let corners = view.corner_points();
    context.set_stroke_style_str("#7382a8");
    context.set_line_width(1.0);
    context.begin_path();
    for i in 0..8 {
        for axis in 0..3 {
            let j = i ^ (1 << axis);
            if i < j {
                context.move_to(corners[i].1 .0 as f64, corners[i].1 .1 as f64);
                context.line_to(corners[j].1 .0 as f64, corners[j].1 .1 as f64);
            }
        }
    }
    context.stroke();
    // Axis letters at the far end of each axis from the origin corner.
    context.set_fill_style_str("#aaa");
    context.set_font("11px system-ui, sans-serif");
    for (axis, letter) in ["x", "y", "z"].iter().enumerate() {
        let end = corners[1 << axis].1;
        let start = corners[0].1;
        let (x, y) = (
            end.0 + (end.0 - start.0) * 0.06,
            end.1 + (end.1 - start.1) * 0.06,
        );
        let _ = context.fill_text(letter, x as f64, y as f64);
    }
}

/// One crosshair axis as a range input.
fn axis_slider(
    session: Session,
    axis: usize,
    label: &'static str,
    class: &'static str,
    show_value: bool,
) -> impl IntoView {
    let max = move || {
        session
            .voxel_shape
            .get()
            .map(|s| s[axis].saturating_sub(1))
            .unwrap_or(0)
    };
    view! {
        <div class=format!("slider-row {class}")>
            <span>{label}</span>
            <input
                type="range"
                min="0"
                max=move || max().to_string()
                step="1"
                prop:value=move || session.crosshair.get()[axis].to_string()
                on:input=move |ev| {
                    if let Ok(value) = event_target_value(&ev).parse::<u32>() {
                        let mut next = session.crosshair.get_untracked();
                        next[axis] = value;
                        session.move_crosshair(next);
                    }
                }
            />
            <Show when=move || show_value>
                <span class="slider-value">{move || format!("{} / {}", session.crosshair.get()[axis], max())}</span>
            </Show>
        </div>
    }
}

/// The Y slider, docked as a column right of the panes so it never covers one.
#[component]
fn YAxisSlider() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <div class="y-axis-dock">{axis_slider(session, 1, "Y", "y-axis", false)}</div>
    }
}

#[component]
fn AxisSliders() -> impl IntoView {
    let session = expect_context::<Session>();
    let has_time = move || session.timepoint_count.get() > 1;
    let slider = move |axis: usize, label: &'static str, class: &'static str, show_value: bool| {
        axis_slider(session, axis, label, class, show_value)
    };
    view! {
        <div class="axis-sliders">
            <Show when=has_time>
                <div class="slider-row time-axis">
                    <span>"T"</span>
                    <input
                        aria-label="Timepoint"
                        type="range"
                        min="0"
                        max=move || session.timepoint_count.get().saturating_sub(1).to_string()
                        step="1"
                        prop:value=move || session.timepoint.get().to_string()
                        on:input=move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse::<u32>() {
                                session.set_timepoint(value);
                            }
                        }
                    />
                    <span class="slider-value">{move || format!("{} / {}", session.timepoint.get(), session.timepoint_count.get().saturating_sub(1))}</span>
                </div>
            </Show>
            {slider(0, "X", "x-axis", false)}
            <Show when=move || session.voxel_shape.get().is_some_and(|shape| shape[2] > 1)>
                {slider(2, "Z", "z-axis", true)}
            </Show>
        </div>
    }
}

#[component]
fn Sidebar() -> impl IntoView {
    let session = expect_context::<Session>();
    let add_choice = RwSignal::new(String::new());
    view! {
        <aside class="control-panel" class:hidden=move || !session.panel_open.get()>
            <div class="layer-block layer-block-first">
                <h3>"Layers"</h3>
                {move || session.layers.get().into_iter().enumerate().map(|(index, layer)| {
                    // The first image layer is the opened dataset; added layers are other
                    // datasets, built from their own tab.
                    let dataset = (index == 0).then(|| session.dataset.get()).flatten();
                    view! { <LayerCard layer=layer dataset=dataset/> }
                }).collect_view()}
                <Show when=move || session.layers.get().is_empty()>
                    <div class="hint">"No image layers yet."</div>
                </Show>
            </div>
            <BookmarkControls/>
            <MovieControls/>
            <FeatureControls/>
            <SamObjectControls/>
            <TrackingControls/>
            <div class="layer-block add-layer">
                <AnnotationControls/>
            </div>
            <div class="layer-block add-layer">
                <h3>"Add layer"</h3>
                <div class="row">
                    <select on:change=move |ev| add_choice.set(event_target_value(&ev))>
                        <option value="">"configured dataset…"</option>
                        {move || session.datasets.get().into_iter().map(|name| { let value = name.clone(); view! { <option value=value>{name}</option> } }).collect_view()}
                    </select>
                    <button class="accent-button" disabled=move || add_choice.get().is_empty() on:click=move |_| session.add_layer(add_choice.get())>"Add"</button>
                </div>
                <div class="hint">"Another configured OME-Zarr rendered in its own box over this one; its levels are chosen per layer."</div>
            </div>
        </aside>
    }
}

#[component]
fn BookmarkControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(false);
    view! {
        <div class="layer-block bookmark-controls">
            <div class="card-header section-card-header">
                <button class="card-disclosure" aria-label="Show or hide bookmarks" aria-expanded=move||expanded.get().to_string()
                    on:click=move |_|expanded.update(|value|*value=!*value)>{move||if expanded.get(){"▼"}else{"▶"}}</button>
                <h3>"Bookmarks"</h3>
                <button class="plain-button compact-button" title="Create a link to the current view" on:click=move |_|session.share_current_view()>"Share"</button>
                <button class="plain-button compact-button" on:click=move |_|{
                    if let Ok(Some(name))=window().prompt_with_message_and_default("Bookmark name","View") {
                        let name=name.trim(); if !name.is_empty(){session.create_bookmark(name.into())}
                    }
                }>"Save"</button>
            </div>
            <Show when=move||expanded.get()>
                <Show when=move||!session.bookmarks.get().is_empty() fallback=||view!{<div class="hint">"No saved views."</div>}>
                    <div class="movie-list">
                        {move||session.bookmarks.get().into_iter().map(|bookmark|{
                            let open_id=bookmark.id.clone(); let update_enabled_id=bookmark.id.clone(); let update_id=bookmark.id.clone(); let share_id=bookmark.id.clone(); let delete_id=bookmark.id.clone(); let selected_id=bookmark.id.clone();
                            view!{<div class="movie-list-row" class:selected=move||session.active_bookmark.get().is_some_and(|v|v.id==selected_id)>
                                <button class="plain-button movie-open" on:click=move |_|session.open_bookmark(open_id.clone())><span>{bookmark.name}</span></button>
                                <button class="icon-button" title="Replace with current view" disabled=move||!session.active_bookmark.get().is_some_and(|v|v.id==update_enabled_id) on:click=move |_|session.update_bookmark_from_current(update_id.clone())>"↻"</button>
                                <button class="icon-button" title="Create shared link" on:click=move |_|session.share_bookmark(share_id.clone())>"↗"</button>
                                <button class="icon-button" title="Delete bookmark" on:click=move |_|if window().confirm_with_message("Delete this bookmark?").unwrap_or(false){session.delete_bookmark(delete_id.clone())}>"×"</button>
                            </div>}
                        }).collect_view()}
                    </div>
                </Show>
                <Show when=move||!session.shared_views.get().is_empty()>
                    <div class="hint">"Shared links"</div>
                    <div class="movie-list">{move||session.shared_views.get().into_iter().map(|share|{
                        let show_token=share.token.clone(); let revoke_token=share.token.clone(); let label=share.source_bookmark_id.as_deref().and_then(|id|session.bookmarks.get_untracked().into_iter().find(|bookmark|bookmark.id==id).map(|bookmark|bookmark.name)).unwrap_or_else(||"Current view".into());
                        view!{<div class="movie-list-row">
                            <button class="plain-button movie-open" title="Show link" on:click=move |_|show_share_link(&format!("/?sharedView={show_token}"))><span>{label}</span><small>{share.token.chars().take(12).collect::<String>()}</small></button>
                            <button class="icon-button" title="Revoke shared link" on:click=move |_|if window().confirm_with_message("Revoke this shared link?").unwrap_or(false){session.revoke_shared_view(revoke_token.clone())}>"×"</button>
                        </div>}
                    }).collect_view()}</div>
                </Show>
            </Show>
        </div>
    }
}

#[component]
fn MovieControls(#[prop(optional)] initially_expanded: bool) -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(initially_expanded);
    let template = RwSignal::new("turntable".to_owned());
    let property_track = RwSignal::new("orientation".to_owned());
    let dragged_keyframe = RwSignal::new(None::<String>);
    view! {
        <div class="layer-block movie-controls">
            <div class="card-header section-card-header">
                <button class="card-disclosure" aria-label="Show or hide movies" aria-expanded=move||expanded.get().to_string()
                    on:click=move |_| expanded.update(|value| *value = !*value)>{move||if expanded.get(){"▼"}else{"▶"}}</button>
                <h3>"Movies"</h3>
                <button class="plain-button compact-button" on:click=move |_| {
                    if let Ok(Some(name)) = window().prompt_with_message_and_default("Movie name", "Turntable") {
                        let name = name.trim();
                        if !name.is_empty() { session.create_movie(name.to_owned()); }
                    }
                }>"New"</button>
            </div>
            <Show when=move||expanded.get()>
                <Show when=move||!session.movies.get().is_empty() fallback=||view!{<div class="hint">"No saved movies."</div>}>
                    <div class="movie-list">
                        {move||session.movies.get().into_iter().map(|movie|{let id=movie.id.clone();let delete_id=movie.id.clone();let selected_id=movie.id.clone();view!{
                            <div class="movie-list-row" class:selected=move||session.movie.get().is_some_and(|active|active.id==selected_id)>
                                <button class="plain-button movie-open" on:click=move |_|session.open_movie(id.clone())>
                                    <span>{movie.name}</span><small>{format!("{} keyframes · {:.1}s",movie.keyframe_count,movie.duration_seconds)}</small>
                                </button>
                                <button class="icon-button" title="Delete movie" aria-label="Delete movie" on:click=move |_|{
                                    if window().confirm_with_message("Delete this movie project?").unwrap_or(false){session.delete_movie(delete_id.clone())}
                                }>"×"</button>
                            </div>
                        }}).collect_view()}
                    </div>
                </Show>
                {move||session.movie.get().map(|project|{
                    let duration=project.duration_seconds;
                    let movie_id=project.id.clone();
                    let movie_revision=project.revision;
                    let movie_origin=session.origin.get_untracked();
                    let movie_dataset=project.dataset_id.clone();
                    let overlays=project.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();
                    view!{
                        <div class="movie-editor">
                            <div class="row movie-actions">
                                <button class="accent-button" on:click=move |_|session.add_movie_keyframe()>"Add keyframe"</button>
                                <button class="plain-button" on:click=move |_|if session.movie_playing.get_untracked(){session.stop_movie_preview()}else{session.preview_movie()}>{move||if session.movie_playing.get(){"Stop"}else{"Preview"}}</button>
                            </div>
                            <div class="row movie-template">
                                <select aria-label="Movie template" on:change=move|ev|template.set(event_target_value(&ev))>
                                    <option value="turntable">"360° turntable"</option>
                                    <option value="rock">"Rocking rotation"</option>
                                    <option value="views">"First to last view"</option>
                                    <option value="time">"Timepoint sweep"</option>
                                    <option value="x-slice">"X slice sweep"</option>
                                    <option value="y-slice">"Y slice sweep"</option>
                                    <option value="z-slice">"Z slice sweep"</option>
                                    <option value="hold">"Pause / hold"</option>
                                    <option value="round-trip">"Round trip"</option>
                                </select>
                                <button class="plain-button" on:click=move |_|session.apply_movie_template(&template.get_untracked())>"Apply template"</button>
                            </div>
                            <input class="movie-scrubber" aria-label="Movie time" type="range" min="0" max=duration.to_string() step="0.01"
                                prop:value=move||session.movie_time.get().to_string()
                                on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.stop_movie_preview();session.seek_movie(value)}/>
                            <div class="movie-time">{move||format!("{:.2} / {:.2} s",session.movie_time.get(),duration)}</div>
                            <div class="movie-storyboard">
                                {project.scene_keyframes.iter().cloned().enumerate().map(|(index,keyframe)|{
                                    let seek=keyframe.at_seconds;
                                    let replace_id=keyframe.id.clone();
                                    let duplicate_id=keyframe.id.clone();
                                    let delete_id=keyframe.id.clone();
                                    let drag_id=keyframe.id.clone();
                                    let drop_id=keyframe.id.clone();
                                    let transition_id=keyframe.id.clone();
                                    let easing_id=keyframe.id.clone();
                                    let thumbnail=movie_keyframe_thumbnail_url(&movie_origin,&movie_dataset,&movie_id,&keyframe.id,movie_revision);
                                    let transition_duration=project.scene_keyframes.get(index+1).map(|next|next.at_seconds-keyframe.at_seconds);
                                    let current_easing=keyframe.easing_to_next;
                                    view!{
                                    <div class="movie-keyframe" draggable="true"
                                        on:dragstart=move |_|dragged_keyframe.set(Some(drag_id.clone()))
                                        on:dragover=move |event|event.prevent_default()
                                        on:drop=move |event|{event.prevent_default();if let Some(from)=dragged_keyframe.get_untracked(){session.reorder_movie_keyframe(from,drop_id.clone())}dragged_keyframe.set(None)}>
                                        <button class="movie-keyframe-preview" title="Show this keyframe" on:click=move |_|session.seek_movie(seek)>
                                            <img src=thumbnail alt=format!("Keyframe {}",index+1) loading="lazy"/>
                                            <span>{index+1}</span><small>{format!("{seek:.1}s")}</small>
                                        </button>
                                        <div class="movie-keyframe-actions">
                                            <button title="Replace with current view" on:click=move |_|session.replace_movie_keyframe(replace_id.clone())>"↻"</button>
                                            <button title="Duplicate keyframe" on:click=move |_|session.duplicate_movie_keyframe(duplicate_id.clone())>"⧉"</button>
                                            <button title="Delete keyframe" on:click=move |_|session.delete_movie_keyframe(delete_id.clone())>"×"</button>
                                        </div>
                                        {transition_duration.map(|seconds|view!{
                                            <div class="movie-transition" title="Transition to the next keyframe">
                                                <label>"Next"<input aria-label="Transition duration in seconds" type="number" min="0" step="0.1" prop:value=format!("{seconds:.2}")
                                                    on:change=move|event|if let Ok(value)=event_target_value(&event).parse(){session.set_movie_transition(transition_id.clone(),value,current_easing)}/></label>
                                                <select aria-label="Transition easing" on:change=move|event|{
                                                    let easing=match event_target_value(&event).as_str(){"linear"=>MovieEasing::Linear,"hold"=>MovieEasing::Hold,_=>MovieEasing::Smooth};
                                                    session.set_movie_transition(easing_id.clone(),seconds,easing)
                                                }>
                                                    <option value="smooth" prop:selected=current_easing==MovieEasing::Smooth>"Smooth"</option>
                                                    <option value="linear" prop:selected=current_easing==MovieEasing::Linear>"Linear"</option>
                                                    <option value="hold" prop:selected=current_easing==MovieEasing::Hold>"Hold"</option>
                                                </select>
                                            </div>
                                        })}
                                    </div>
                                }}).collect_view()}
                            </div>
                            <details class="movie-track-editor">
                                <summary>{format!("Property tracks ({})",project.tracks.len())}</summary>
                                <div class="row">
                                    <select aria-label="Property track" on:change=move|event|property_track.set(event_target_value(&event))>
                                        <option value="orientation">"Camera orientation"</option>
                                        <option value="focus">"Camera focus"</option>
                                        <option value="zoom">"Camera zoom"</option>
                                        <option value="time">"Dataset time"</option>
                                        <option value="depth">"Ray depth"</option>
                                        <option value="slice-x">"X slice"</option>
                                        <option value="slice-y">"Y slice"</option>
                                        <option value="slice-z">"Z slice"</option>
                                    </select>
                                    <button class="plain-button" on:click=move |_|session.add_movie_property_track(&property_track.get_untracked())>"Add"</button>
                                </div>
                                <div class="movie-track-list">
                                    {project.tracks.iter().enumerate().map(|(index,track)|view!{
                                        <div><span>{movie_track_label(track)}</span><button title="Remove property track" on:click=move |_|session.remove_movie_track(index)>"×"</button></div>
                                    }).collect_view()}
                                </div>
                            </details>
                            <div class="movie-overlay-settings">
                                <label><input type="checkbox" prop:checked=overlays.scale_bar on:change=move|event|{
                                    if let Some(movie)=session.movie.get_untracked(){let current=movie.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();session.update_movie_overlays(event_target_checked(&event),current.timestamp,current.title)}
                                }/>" Scale bar"</label>
                                <label><input type="checkbox" prop:checked=overlays.timestamp on:change=move|event|{
                                    if let Some(movie)=session.movie.get_untracked(){let current=movie.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();session.update_movie_overlays(current.scale_bar,event_target_checked(&event),current.title)}
                                }/>" Time"</label>
                                <label class="movie-title">"Title"<input type="text" placeholder="none" prop:value=overlays.title.unwrap_or_default() on:change=move|event|{
                                    if let Some(movie)=session.movie.get_untracked(){let current=movie.scene_keyframes.first().map(|keyframe|keyframe.scene.overlays.clone()).unwrap_or_default();session.update_movie_overlays(current.scale_bar,current.timestamp,Some(event_target_value(&event)))}
                                }/></label>
                            </div>
                            <div class="movie-export-settings">
                                <label>"Width" <input type="number" min="16" max="8192" prop:value=project.default_render.width.to_string()
                                    on:change=move|ev|if let Ok(width)=event_target_value(&ev).parse(){if let Some(movie)=session.movie.get_untracked(){session.update_movie_render_settings(width,movie.default_render.height,movie.default_render.frames_per_second,movie.default_render.format)}}/></label>
                                <label>"Height" <input type="number" min="16" max="8192" prop:value=project.default_render.height.to_string()
                                    on:change=move|ev|if let Ok(height)=event_target_value(&ev).parse(){if let Some(movie)=session.movie.get_untracked(){session.update_movie_render_settings(movie.default_render.width,height,movie.default_render.frames_per_second,movie.default_render.format)}}/></label>
                                <label>"FPS" <input type="number" min="1" max="240" prop:value=project.default_render.frames_per_second.to_string()
                                    on:change=move|ev|if let Ok(fps)=event_target_value(&ev).parse(){if let Some(movie)=session.movie.get_untracked(){session.update_movie_render_settings(movie.default_render.width,movie.default_render.height,fps,movie.default_render.format)}}/></label>
                                <label>"Format" <select on:change=move|ev|{let format=match event_target_value(&ev).as_str(){"webm"=>MovieOutputFormat::WebmVp9,"frames"=>MovieOutputFormat::PngSequence,_=>MovieOutputFormat::Mp4H264};if let Some(movie)=session.movie.get_untracked(){session.update_movie_render_settings(movie.default_render.width,movie.default_render.height,movie.default_render.frames_per_second,format)}}>
                                    <option value="mp4" prop:selected=project.default_render.format==MovieOutputFormat::Mp4H264>"MP4 / H.264"</option>
                                    <option value="webm" prop:selected=project.default_render.format==MovieOutputFormat::WebmVp9>"WebM / VP9"</option>
                                    <option value="frames" prop:selected=project.default_render.format==MovieOutputFormat::PngSequence>"PNG sequence"</option>
                                </select></label>
                            </div>
                            <button class="accent-button movie-render" on:click=move |_|session.render_movie()>"Render in background"</button>
                        </div>
                    }
                })}
            </Show>
        </div>
    }
}

fn movie_track_label(track: &MovieTrack) -> String {
    match track {
        MovieTrack::CameraOrientation { .. } => "Camera orientation".into(),
        MovieTrack::CameraFocus { .. } => "Camera focus".into(),
        MovieTrack::CameraZoom { .. } => "Camera zoom".into(),
        MovieTrack::Timepoint { .. } => "Dataset time".into(),
        MovieTrack::SlicePosition { axis, .. } => format!(
            "{} slice",
            ["X", "Y", "Z"].get(*axis as usize).unwrap_or(&"?")
        ),
        MovieTrack::DepthScale { .. } => "Ray depth".into(),
        MovieTrack::ChannelEnabled { channel_key, .. } => {
            format!("Channel {channel_key} visibility")
        }
        MovieTrack::ChannelColor { channel_key, .. } => format!("Channel {channel_key} colour"),
        MovieTrack::ChannelWindow { channel_key, .. } => format!("Channel {channel_key} window"),
        MovieTrack::ChannelOpacity { channel_key, .. } => format!("Channel {channel_key} opacity"),
        MovieTrack::ChannelInverted { channel_key, .. } => {
            format!("Channel {channel_key} inversion")
        }
        MovieTrack::LayerOpacity { layer_key, .. } => format!("Layer {layer_key} opacity"),
        MovieTrack::LayerVisibility { layer_key, .. } => format!("Layer {layer_key} visibility"),
    }
}

#[component]
fn MoviePane() -> impl IntoView {
    view! {
        <section class="pane movie-pane">
            <MovieControls initially_expanded=true/>
        </section>
    }
}

#[component]
fn CardMenu(on_delete: Callback<()>) -> impl IntoView {
    view! {
        <details class="card-menu">
            <summary aria-label="Layer actions" title="Layer actions">"…"</summary>
            <div class="card-menu-popover">
                <button title="Remove this block from the current viewer session" on:click=move |_| on_delete.run(())>"Delete"</button>
            </div>
        </details>
    }
}

#[component]
fn ObjectCardMenu(name: String, table_status: String, view_status: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let export_all = name.clone();
    let export_toggled = name.clone();
    let export_gated = name.clone();
    let export_deleted = name.clone();
    let delete_name = name;
    view! {
        <details class="card-menu">
            <summary aria-label="Object actions" title="Object actions">"…"</summary>
            <div class="card-menu-popover object-card-menu">
                <span>"Status"</span>
                <div class="object-menu-status">{table_status}</div>
                <div class="object-menu-status">{view_status}</div>
                <hr/>
                <span>"Export"</span>
                <button on:click=move |_| session.export_objects(export_all.clone(), ExportPopulation::All)>"All objects"</button>
                <button on:click=move |_| session.export_objects(export_toggled.clone(), ExportPopulation::Toggled)>"Included objects"</button>
                <button on:click=move |_| session.export_objects(export_gated.clone(), ExportPopulation::Gated)>"Current gate"</button>
                <button on:click=move |_| session.export_objects(export_deleted.clone(), ExportPopulation::Deleted)>"Deleted objects"</button>
                <hr/>
                <button on:click=move |_| session.trash_segmentation(delete_name.clone())>"Delete result"</button>
            </div>
        </details>
    }
}

fn flatten_object_value(prefix: &str, value: &serde_json::Value, rows: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(values) => {
            for (name, value) in values {
                let name = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten_object_value(&name, value, rows);
            }
        }
        serde_json::Value::Null => rows.push((prefix.to_owned(), "—".into())),
        serde_json::Value::String(value) => rows.push((prefix.to_owned(), value.clone())),
        other => rows.push((prefix.to_owned(), other.to_string())),
    }
}

#[component]
fn ObjectInspectionTable(value: serde_json::Value) -> impl IntoView {
    let mut rows = Vec::new();
    flatten_object_value("", &value, &mut rows);
    view! {
        <table class="object-inspection">
            <tbody>{rows.into_iter().map(|(name, value)| view! { <tr><th>{name}</th><td>{value}</td></tr> }).collect_view()}</tbody>
        </table>
    }
}

/// Persistent SAM data belongs with the other annotation data in the sidebar. The ribbon only
/// contains actions that operate on the image.
#[component]
fn SamObjectControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(HashSet::<String>::new());
    view! {
        <div class="layer-block sam-object-controls">
            <h3>"SAM objects"</h3>
            <div class="sam-object-settings">
                <label class="compact-control">"Model"
                    <select aria-label="Segmentation model" title="Immutable model revision used for preview and acceptance"
                        disabled=move || session.segmentation_models.get().is_empty()
                        on:change=move |ev| {
                            let revision = event_target_value(&ev);
                            session.sam_model_revision_id.set((!revision.is_empty()).then_some(revision));
                            session.sam_preview.set(None);
                            session.sam_corrections.set(Vec::new());
                            session.sam_correction_redo.set(Vec::new());
                            session.queue_sam_work_area_save();
                            session.status.set("Segmentation model changed; run Preview again".into());
                        }>
                        <Show when=move || !session.segmentation_models.get().is_empty()
                            fallback=|| view! { <option value="">"Development predictor"</option> }>
                            {move || session.segmentation_models.get().into_iter().filter(|model| !model.archived).map(|model| {
                                let revision = model.revision_id.clone();
                                let selected_revision = revision.clone();
                                let label = if model.deployment_aliases.is_empty() { model.display_name } else {
                                    format!("{} ({})", model.display_name, model.deployment_aliases.join(", "))
                                };
                                view! { <option value=revision prop:selected=move || session.sam_model_revision_id.get().as_deref() == Some(selected_revision.as_str())>{label}</option> }
                            }).collect_view()}
                        </Show>
                    </select>
                </label>
                <div class="sam-type-list" aria-label="SAM annotation types">
                    <span class="sam-list-label">"Types"</span>
                    {move || session.sam_label_schema.get().classes.into_iter()
                        .filter(|class| !class.disabled)
                        .map(|class| {
                            let class_id = class.class_id;
                            let color = class.color_rgba;
                            view! {
                                <button class="sam-type-row" class:active=move || session.sam_active_class_id.get() == class_id
                                    title="Select this annotation type"
                                    on:click=move |_| session.set_sam_annotation_type(class_id)>
                                    <span class="sam-type-color" style:background-color=format!("rgba({},{},{},{})", color[0], color[1], color[2], f64::from(color[3])/255.0)></span>
                                    <span>{class.name}</span>
                                </button>
                            }
                        }).collect_view()}
                </div>
                <div class="row">
                    <button class="plain-button" on:click=move |_| session.new_sam_annotation_type()>"New type…"</button>
                    <button class="plain-button" on:click=move |_| session.rename_sam_annotation_type()>"Rename…"</button>
                    <button class="plain-button"
                        disabled=move || !session.sam_work_areas.get().iter().any(|area| !area.published_results.is_empty())
                        title="Copy the saved labels, prompts, image settings, and type names into an immutable training set"
                        on:click=move |_| session.create_sam_training_snapshot()>"Create training set…"</button>
                </div>
            </div>
            <Show when=move || !session.sam_work_areas.get().is_empty()
                fallback=|| view! { <div class="hint">"No work areas."</div> }>
                {move || session.sam_work_areas.get().into_iter().map(|area| {
                    let id = area.id.clone();
                    let disclosure_id = id.clone();
                    let select_id = id.clone();
                    let delete_id = id.clone();
                    let open = expanded.get().contains(&id);
                    let active = session.sam_work_area.get().as_ref().is_some_and(|selected| selected.id == id);
                    let result_count = area.published_results.len();
                    view! {
                        <div class="feature-card sam-object-card" class:active=active>
                            <div class="card-header">
                                <button class="card-disclosure" aria-label="Show or hide SAM objects" aria-expanded=open.to_string()
                                    on:click=move |_| expanded.update(|ids| {
                                        if !ids.remove(&disclosure_id) { ids.insert(disclosure_id.clone()); }
                                    })>{if open { "▼" } else { "▶" }}</button>
                                <button class="card-title sam-area-title" class:active=active
                                    title="Make this the active SAM work area"
                                    on:click=move |_| session.select_sam_work_area(Some(select_id.clone()))>{area.name.clone()}</button>
                                <span class="layer-meta">{format!("{result_count} saved labels")}</span>
                                <CardMenu on_delete=Callback::new(move |_| session.delete_sam_work_area_by_id(delete_id.clone()))/>
                            </div>
                            <div class="card-content" class:hidden=!open>
                                <div class="feature-inspection">{format!("{} · slice {} · {}×{} px", area.plane.label(), area.z, area.bounds[2]-area.bounds[0], area.bounds[3]-area.bounds[1])}</div>
                                <Show when=move || result_count == 0>
                                    <div class="hint">"No saved labels."</div>
                                </Show>
                                {area.published_results.into_iter().map(|result| {
                                    let class_name = result.annotation_class.as_ref().map(|class| class.name.as_str()).unwrap_or("untyped");
                                    view! { <div class="sam-published-object">
                                        <span>{format!("{} · ID {}", result.result_name, result.label_id)}</span>
                                        <span class="layer-meta">{format!("{} · {} px", class_name, result.foreground_voxels)}</span>
                                    </div> }
                                }).collect_view()}
                            </div>
                        </div>
                    }
                }).collect_view()}
            </Show>
        </div>
    }
}

#[component]
fn FeatureControls() -> impl IntoView {
    let session = expect_context::<Session>();
    view! {
        <Show when=move||!session.label_layers.get().is_empty()>
            <div class="layer-block"><h3>"Labels" <Show when=move||session.label_layers.get().iter().any(|label|label.selections().next().is_some())><button class="plain-button compact-button" title="Clear every label selection" on:click=move|_|session.clear_label_selection()>"Unselect"</button></Show></h3>
            {move||session.label_layers.get().into_iter().map(|label|{let name=label.summary.name.clone();let expand_name=name.clone();let edit_name=name.clone();let opacity_name=name.clone();let color_name=name.clone();let outline_name=name.clone();let hover_outline_name=name.clone();let fragment_name=name.clone();let isolate_name=name.clone();let all_shape_name=name.clone();let all_shade_name=name.clone();let selected_color_mode_name=name.clone();let selected_color_name=name.clone();let shade_name=name.clone();let shape_name=name.clone();let toggled_name=name.clone();let restore_name=name.clone();let delete_name=name.clone();let merge_name=name.clone();let undo_name=name.clone();let segment_map=label.segment_map.clone();let can_edit_map=label.summary.has_segment_map||segment_map.as_ref().is_some_and(|map|map.present);let merge_pick=label.merge_pick;let selection_count=label.selections().count();let color_domains=label.summary.identity_graph.as_ref().and_then(|metadata|ngff_label_map::IdentityGraph::new(metadata.clone()).ok().map(|graph|(metadata,graph))).map(|(metadata,graph)|metadata.domains.iter().filter(|(domain,descriptor)|descriptor.role!="fragment"&&domain!=&&metadata.default_display_domain&&graph.path(&metadata.default_display_domain,domain).is_ok()).map(|(domain,descriptor)|(domain.clone(),descriptor.role.clone())).collect::<Vec<_>>()).unwrap_or_default();view!{
                <div class="feature-card">
                    <div class="card-header">
                        <button class="card-disclosure" aria-label="Show or hide label settings" aria-expanded=label.expanded.to_string() on:click=move|_|session.label_layers.update(|layers|if let Some(layer)=layers.iter_mut().find(|layer|layer.summary.name==expand_name){layer.expanded=!layer.expanded})>{if label.expanded{"▼"}else{"▶"}}</button>
                        <label class="card-title"><input type="checkbox" prop:checked=label.visible on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==edit_name){v.visible=checked});session.feature_generation.update(|v|*v=v.wrapping_add(1));}/>{name.clone()}</label>
                        {label.summary.has_color_table.then(||view!{<span class="layer-meta">"image-label colors"</span>})}
                        {(label.summary.timepoints>1).then(||{let count=label.summary.timepoints;view!{<span class="layer-meta">{move||format!("frame {} of {count}",session.timepoint.get().min(count-1)+1)}</span>}})}
                        {(selection_count>0).then(||view!{<span class="layer-meta">{format!("{selection_count} selected")}</span>})}
                        <CardMenu on_delete=Callback::new(move |_|session.trash_segmentation(delete_name.clone()))/>
                    </div>
                    <div class="card-content" class:hidden=!label.expanded>
                        <label class="compact-control">"Opacity" <input type="range" min="0" max="1" step="0.05" prop:value=label.opacity.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==opacity_name){v.opacity=value});session.object_marker_cache.set_value(None);session.request_volume();}/></label>
                        {(!color_domains.is_empty()).then(||view!{<label class="compact-control">"Color by "<select on:change=move|ev|{let value=event_target_value(&ev);let target=if value.is_empty(){None}else{ngff_label_map::DomainId::new(value).ok()};session.label_layers.update(|layers|if let Some(layer)=layers.iter_mut().find(|layer|layer.summary.name==color_name){layer.color_domain=target});session.tile_generation.update(|v|*v=v.wrapping_add(1));session.object_marker_cache.set_value(None);session.request_volume();}><option value="" prop:selected=label.color_domain.is_none()>"Object ID"</option>{color_domains.into_iter().map(|(domain,role)|{let value=domain.as_str().to_owned();let selected=label.color_domain.as_ref()==Some(&domain);let title=match role.as_str(){"track"=>"Track ID","lineage"=>"Lineage","class"=>"Class",_=>role.as_str()}.to_owned();view!{<option value=value prop:selected=selected>{title}</option>}}).collect_view()}</select></label>})}
                        <div class="row"><label><input type="checkbox" prop:checked=label.outline on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==outline_name){v.outline=checked});session.feature_generation.update(|v|*v=v.wrapping_add(1));}/>" Outlines"</label><label title="Highlight only the boundary of the label under the mouse"><input type="checkbox" prop:checked=label.hover_outline on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==hover_outline_name){v.hover_outline=checked});}/>" Hovered border"</label></div>
                        <div class="row label-visualization-controls">
                            <label title="Tint individual source fragments and show seams inside mapped objects"><input type="checkbox" disabled=!can_edit_map prop:checked=label.show_fragments on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==fragment_name){v.show_fragments=checked});session.tile_generation.update(|v|*v=v.wrapping_add(1));}/>" Fragment structure"</label>
                            <label title="Show only the selected identity in this label layer"><input type="checkbox" prop:checked=label.isolate on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==isolate_name){v.isolate=checked});session.feature_generation.update(|v|*v=v.wrapping_add(1));}/>" Isolate"</label>
                        </div>
                        <div class="row label-visualization-controls">
                            <label class="compact-control" title="Render every nonzero identity from this label layer in 3D">"All labels in 3D "<select prop:value=if !label.show_all_3d{"none"}else if !label.all_3d_surface_only{"filled"}else if label.all_3d_excludes_volume_boundary{"surface-inner"}else{"surface-edge"} on:change=move|ev|{let mode=event_target_value(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==all_shape_name){v.show_all_3d=mode!="none";v.all_3d_surface_only=matches!(mode.as_str(),"surface-edge"|"surface-inner");v.all_3d_excludes_volume_boundary=mode=="surface-inner"});session.object_marker_cache.set_value(None);session.request_volume();}><option value="none">"None"</option><option value="filled">"Filled volume"</option><option value="surface-edge">"Surface · include volume edge"</option><option value="surface-inner">"Surface · exclude volume edge"</option></select></label>
                            <label title="Shade all labels using smoothed boundary normals"><input type="checkbox" disabled=!label.show_all_3d prop:checked=label.shade_all_3d on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==all_shade_name){v.shade_all_3d=checked});session.object_marker_cache.set_value(None);session.request_volume();}/>" Shade all"</label>
                        </div>
                        <div class="row label-visualization-controls">
                            <label class="compact-control" title="Choose how the selected identity from this label layer is rendered in 3D">"Selected in 3D "<select prop:value=if !label.highlight_selected_3d{"none"}else if !label.selected_surface_only{"filled"}else if label.selected_surface_excludes_volume_boundary{"surface-inner"}else{"surface-edge"} on:change=move|ev|{let mode=event_target_value(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==shape_name){v.highlight_selected_3d=mode!="none";v.selected_surface_only=matches!(mode.as_str(),"surface-edge"|"surface-inner");v.selected_surface_excludes_volume_boundary=mode=="surface-inner"});session.object_marker_cache.set_value(None);session.request_volume();}><option value="none">"None"</option><option value="filled">"Filled volume"</option><option value="surface-edge">"Surface · include volume edge"</option><option value="surface-inner">"Surface · exclude volume edge"</option></select></label>
                            <label class="compact-control" title="Use each selected identity's categorical label color, or override it">"3D color "<select prop:value=if label.selected_3d_color.is_none(){"label"}else{"custom"} on:change=move|ev|{let custom=event_target_value(&ev)=="custom";session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==selected_color_mode_name){v.selected_3d_color=custom.then_some(v.selected_3d_color.unwrap_or([0,229,255]))});session.object_marker_cache.set_value(None);session.request_volume();}><option value="label">"Label color"</option><option value="custom">"Custom"</option></select></label>
                            {label.selected_3d_color.map(|custom|view!{<label title="Custom color for this label layer's selected labels in 3D"><input type="color" aria-label="Custom selected-label color" prop:value=color_hex(custom) on:input=move|ev|if let Some(color)=parse_color_hex(&event_target_value(&ev)){session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==selected_color_name){v.selected_3d_color=Some(color)});session.object_marker_cache.set_value(None);session.request_volume();}/></label>})}
                            <label title="Shade the selected label using smoothed boundary normals"><input type="checkbox" disabled=!label.highlight_selected_3d prop:checked=label.shade_selected_3d on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==shade_name){v.shade_selected_3d=checked});session.object_marker_cache.set_value(None);session.request_volume();}/>" Shade label"</label>
                        </div>
                        <label><input type="checkbox" prop:checked=label.toggled_only on:change=move|ev|{let checked=event_target_checked(&ev);session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==toggled_name){v.toggled_only=checked});session.tile_generation.update(|v|*v=v.wrapping_add(1));}/>" Included IDs only"</label>
                        {label.review.as_ref().filter(|review|!review.recently_deleted.is_empty()).map(|review|view!{<div class="recently-deleted">{review.recently_deleted.iter().copied().map(|id|{let name=restore_name.clone();view!{<button class="plain-button" on:click=move|_|session.mutate_label_review(name.clone(),vec![id],ReviewOperation::Restore)>{format!("Restore {id}")}</button>}}).collect_view()}</div>})}
                        <div class="row proofread-controls">
                            <button class="plain-button" class:active=merge_pick.is_some() disabled=!can_edit_map title="Click a segment, then the segment to merge it with" on:click=move|_|session.label_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==merge_name){v.merge_pick=if v.merge_pick.is_some(){None}else{Some(MergePick::First)}})>{match merge_pick{None=>"Merge…".to_owned(),Some(MergePick::First)=>"Merge: pick segment A".to_owned(),Some(MergePick::Second(a))=>format!("Merge {a} with: pick B")}}</button>
                            <button class="plain-button" title="Undo the latest segment map edit" disabled=!segment_map.as_ref().is_some_and(|m|m.can_undo) on:click=move|_|session.undo_segment_map(undo_name.clone())>"Undo merge"</button>
                            {segment_map.as_ref().filter(|m|m.present).map(|m|view!{<span class="layer-meta" title=format!("{} mapped fragments, stored in the {}",m.fragments,m.storage)>{format!("map rev {}",m.revision)}</span>})}
                        </div>
                    </div>
                </div>
            }}).collect_view()}</div>
        </Show>
        <Show when=move||!session.measurement_tables.get().is_empty()>
            <div class="layer-block"><h3>"Measurement tables"</h3>
            {move||session.measurement_tables.get().into_iter().map(|table|{let name=table.summary.name.clone();let expand_name=name.clone();let color_name=name.clone();let delete_name=name.clone();view!{
                <div class="feature-card"><div class="card-header">
                    <button class="card-disclosure" aria-label="Show or hide measurement settings" aria-expanded=table.expanded.to_string() on:click=move|_|session.measurement_tables.update(|tables|if let Some(table)=tables.iter_mut().find(|table|table.summary.name==expand_name){table.expanded=!table.expanded})>{if table.expanded{"▼"}else{"▶"}}</button>
                    <span class="card-title">{name.clone()}</span><span class="layer-meta">{format!("{} rows{}",table.summary.count,table.summary.region.as_ref().map(|v|format!(" · {v}")).unwrap_or_default())}</span>
                    <CardMenu on_delete=Callback::new(move |_|{session.measurement_tables.update(|tables|tables.retain(|v|v.summary.name!=delete_name));session.feature_generation.update(|v|*v=v.wrapping_add(1));})/>
                </div>
                <div class="card-content" class:hidden=!table.expanded>
                <label class="compact-control">"Paint labels"<select on:change=move|ev|{let selected=event_target_value(&ev).parse::<usize>().ok();session.measurement_tables.update(|tables|if let Some(v)=tables.iter_mut().find(|v|v.summary.name==color_name){v.color_by=selected;v.filter=selected.and_then(|i|v.summary.columns.get(i).and_then(|c|c.range))});session.feature_generation.update(|v|*v=v.wrapping_add(1));}><option value="">"off"</option>{table.summary.columns.iter().enumerate().map(|(i,column)|view!{<option value=i.to_string() prop:selected=table.color_by==Some(i)>{column.name.clone()}</option>}).collect_view()}</select></label>
                {table.color_by.and_then(|column|table.summary.columns.get(column).and_then(|c|c.range).map(|full|(column,full))).map(|(_column,full)|{let range=table.filter.unwrap_or(full);let low=name.clone();let high=name.clone();view!{<div class="measurement-filter"><span>"visible"</span><input type="number" step="any" prop:value=range[0].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.measurement_tables.update(|tables|if let Some(v)=tables.iter_mut().find(|v|v.summary.name==low){let mut range=v.filter.unwrap_or(full);range[0]=value.min(range[1]);v.filter=Some(range)});session.feature_generation.update(|v|*v=v.wrapping_add(1));}}/><span>"–"</span><input type="number" step="any" prop:value=range[1].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.measurement_tables.update(|tables|if let Some(v)=tables.iter_mut().find(|v|v.summary.name==high){let mut range=v.filter.unwrap_or(full);range[1]=value.max(range[0]);v.filter=Some(range)});session.feature_generation.update(|v|*v=v.wrapping_add(1));}}/></div>}})}
                </div>
                </div>
            }}).collect_view()}</div>
        </Show>
        <Show when=move||!session.object_layers.get().is_empty()>
            <div class="layer-block"><h3>"Objects & measurements"</h3>
            {move||session.object_layers.get().into_iter().map(|layer|{let name=layer.summary.name.clone();let count_plane=session.view_mode.get().single_plane().unwrap_or(Plane::Xy);let drawn=session.object_drawn_counts.get()[count_plane.index()].get(&name).copied().unwrap_or(0);let table_status=match layer.summary.timepoints{Some(count)=>format!("{} rows · t {}/{}",layer.summary.count,session.timepoint.get()+1,count),None=>format!("{} rows",layer.summary.count)};let view_status=if *layer.plane_too_dense.get(count_plane){format!("{} detections in view · zoom in to show them (limit 100,000)",layer.plane_totals.get(count_plane))}else if layer.visible&&*layer.plane_decimated.get(count_plane){format!("{drawn} drawn · showing a {} sample of {} in view · zoom in for all",layer.plane_points.get(count_plane).len(),layer.plane_totals.get(count_plane))}else if layer.visible&&drawn!=layer.plane_points.get(count_plane).len(){format!("{drawn} drawn · {} loaded",layer.plane_points.get(count_plane).len())}else if layer.visible{format!("{drawn} detections in view")}else{"Hidden".into()};let gated_count=session.gate_editor.get().filter(|editor|editor.object_name==name).and_then(|editor|editor.response.map(|response|response.matching));let expand_name=name.clone();let visible_name=name.clone();let color_name=name.clone();let size_name=name.clone();let opacity_name=name.clone();let slab_name=name.clone();let color_by_name=name.clone();let size_by_name=name.clone();let mode_name=name.clone();let gate_mode_name=name.clone();let restore_name=name.clone();let undo_name=name.clone();let isolate_3d_name=name.clone();let selected_id=selected_object_id(&layer);let tracking=session.tracking.get();view!{
                <div class="feature-card">
                    <div class="card-header">
                        <button class="card-disclosure" aria-label="Show or hide object settings" aria-expanded=layer.expanded.to_string() on:click=move|_|session.object_layers.update(|layers|if let Some(layer)=layers.iter_mut().find(|layer|layer.summary.name==expand_name){layer.expanded=!layer.expanded})>{if layer.expanded{"▼"}else{"▶"}}</button>
                        <label class="card-title"><input type="checkbox" prop:checked=layer.visible on:change=move|ev|{let checked=event_target_checked(&ev);session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==visible_name){v.visible=checked;if !checked{v.plane_points=PerPlane::from_fn(|_|Vec::new());v.plane_totals=PerPlane::from_fn(|_|0);v.plane_too_dense=PerPlane::from_fn(|_|false);v.plane_decimated=PerPlane::from_fn(|_|false)}});session.feature_generation.update(|v|*v=v.wrapping_add(1));}/>{name.clone()}</label>
                        {selected_id.map(|id|view!{<span class="layer-meta selected-object-id">{format!("Selected: ID {id}")}</span>})}
                        <ObjectCardMenu name=name.clone() table_status=table_status view_status=view_status/>
                    </div>
                    <div class="card-content" class:hidden=!layer.expanded>
                    <div class="row"><label>"Color "<input type="color" prop:value=color_hex(layer.color) on:input=move|ev|if let Some(value)=parse_color_hex(&event_target_value(&ev)){session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==color_name){v.color=value});session.feature_generation.update(|v|*v=v.wrapping_add(1));}/></label></div>
                    <label class="compact-control">"Size"<input type="range" min="2" max="40" step="1" prop:value=layer.size.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==size_name){v.size=value});session.request_volume();}/></label>
                    <label class="compact-control">"Opacity"<input type="range" min="0" max="1" step="0.05" prop:value=layer.opacity.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==opacity_name){v.opacity=value})}/></label>
                    <label class="compact-control">"Show"<select on:change=move|ev|{let mode=match event_target_value(&ev).as_str(){"toggled"=>ObjectDisplayMode::Toggled,"gated"=>ObjectDisplayMode::Gated,_=>ObjectDisplayMode::All};session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==mode_name){v.display_mode=mode});session.feature_generation.update(|v|*v=v.wrapping_add(1));}><option value="all" prop:selected=layer.display_mode==ObjectDisplayMode::All>"all"</option><option value="toggled" prop:selected=layer.display_mode==ObjectDisplayMode::Toggled>"toggled"</option><option value="gated" disabled=move||session.gate_editor.get().as_ref().is_none_or(|editor|editor.object_name!=gate_mode_name||editor.gate.all.is_empty()) prop:selected=layer.display_mode==ObjectDisplayMode::Gated>"gated"</option></select></label>
                    <label title="Render only the selected object from this table in the 3D view"><input type="checkbox" disabled=selected_id.is_none() prop:checked=layer.isolate_selected_3d on:change=move|ev|{let checked=event_target_checked(&ev);session.object_layers.update(|layers|for v in layers{v.isolate_selected_3d=checked&&v.summary.name==isolate_3d_name});session.object_marker_cache.set_value(None);session.request_volume();}/><span>" Only selected in 3D"</span></label>
                    {layer.review.as_ref().map(|review|view!{<div class="feature-inspection">{format!("{} total · {} toggled{} · {} deleted",review.total,review.toggled,gated_count.map(|count|format!(" · {count} gated")).unwrap_or_default(),review.deleted)}</div>})}
                    {layer.review.as_ref().filter(|review|review.can_undo).map(|_|view!{<button class="plain-button" on:click=move|_|session.mutate_object_review(undo_name.clone(),Vec::new(),ReviewOperation::Undo)>"Undo gate application"</button>})}
                    {layer.review.as_ref().filter(|review|!review.recently_deleted.is_empty()).map(|review|view!{<details><summary>{format!("Recently deleted ({})",review.recently_deleted.len())}</summary><div class="recently-deleted">{review.recently_deleted.iter().copied().map(|id|{let name=restore_name.clone();view!{<button class="plain-button" on:click=move|_|session.mutate_object_review(name.clone(),vec![id],ReviewOperation::Restore)>{format!("Restore {id}")}</button>}}).collect_view()}</div></details>})}
                    {layer.summary.has_z.then(||view!{<label class="compact-control">"Z slab"<input type="range" min="0" max="64" step="1" prop:value=layer.slab.to_string() on:input=move|ev|if let Ok(value)=event_target_value(&ev).parse(){session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==slab_name){v.slab=value});session.feature_generation.update(|v|*v=v.wrapping_add(1));}/></label>})}
                    {let categorical_name=name.clone();view!{<label title="Colour each value of the column by its own hashed colour (as label ids are) instead of on a ramp"><input type="checkbox" prop:checked=layer.categorical on:change=move|ev|{let value=event_target_checked(&ev);session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==categorical_name){v.categorical=value});session.feature_generation.update(|v|*v=v.wrapping_add(1));session.request_volume();}/>" Categorical colours"</label>}}
                    <label class="compact-control">"Color by"<select on:change=move|ev|{let value:Option<usize>=event_target_value(&ev).parse().ok();session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==color_by_name){v.color_by=value;let tracked=session.tracking.get_untracked();v.categorical=value.and_then(|i|v.summary.columns.get(i)).is_some_and(|column|is_identity_column(&column.name,&v.summary,&tracked))});session.feature_generation.update(|v|*v=v.wrapping_add(1));}><option value="">"fixed"</option>{layer.summary.columns.iter().enumerate().filter(|(_,v)|v.numeric).map(|(i,v)|view!{<option value=i.to_string() prop:selected=layer.color_by==Some(i)>{v.name.clone()}</option>}).collect_view()}</select></label>
                    <label class="compact-control" title="3D marker size: a numeric voxel-count column draws each object as a sphere of that volume">"3D size by"<select on:change=move|ev|{let value=event_target_value(&ev).parse().ok();session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==size_by_name){v.size_by=value});session.feature_generation.update(|v|*v=v.wrapping_add(1));}><option value="">"fixed (Size)"</option>{layer.summary.columns.iter().enumerate().filter(|(_,v)|v.numeric).map(|(i,v)|view!{<option value=i.to_string() prop:selected=layer.size_by==Some(i)>{v.name.clone()}</option>}).collect_view()}</select></label>
                    <details class="object-filter-menu"><summary>"Measurement filters"</summary><div>
                    {layer.summary.columns.iter().enumerate().filter(|(_,meta)|!is_identity_column(&meta.name,&layer.summary,&tracking)).filter_map(|(column,meta)|meta.range.map(|range|{let filter=layer.filters[column].unwrap_or(range);let low_name=name.clone();let high_name=name.clone();view!{<div class="measurement-filter"><span>{meta.name.clone()}</span><input type="number" step="any" prop:value=filter[0].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==low_name){let mut f=v.filters[column].unwrap_or(range);f[0]=value.min(f[1]);v.filters[column]=Some(f)});session.feature_generation.update(|v|*v=v.wrapping_add(1));}}/><span>"–"</span><input type="number" step="any" prop:value=filter[1].to_string() on:change=move|ev|{if let Ok(value)=event_target_value(&ev).parse::<f64>(){session.object_layers.update(|layers|if let Some(v)=layers.iter_mut().find(|v|v.summary.name==high_name){let mut f=v.filters[column].unwrap_or(range);f[1]=value.max(f[0]);v.filters[column]=Some(f)});session.feature_generation.update(|v|*v=v.wrapping_add(1));}}/></div>}})).collect_view()}
                    </div></details>
                    {(layer.visible&&layer.plane_decimated.iter().any(|(_,value)|*value)).then(||view!{<div class="feature-inspection">{format!("XZ/YZ: sampled {} of {} / {} of {} in slab",layer.plane_points.xz.len(),layer.plane_totals.xz,layer.plane_points.yz.len(),layer.plane_totals.yz)}</div>})}
                    {selected_id.map(|id|(id,layer.selected.as_ref().and_then(|selected|selected.get("toggled")).and_then(|v|v.as_bool()).unwrap_or(true))).map(|(id,toggled)|{let toggle_name=name.clone();let delete_object_name=name.clone();view!{<div class="row"><button class="plain-button" on:click=move|_|session.mutate_object_review(toggle_name.clone(),vec![id],if toggled{ReviewOperation::Exclude}else{ReviewOperation::Include})>{if toggled{"Exclude"}else{"Include"}}</button><button class="plain-button" on:click=move|_|session.mutate_object_review(delete_object_name.clone(),vec![id],ReviewOperation::Delete)>"Delete object"</button></div>}})}
                    {layer.selected.clone().map(|selected|view!{<ObjectInspectionTable value=selected/>})}
                    </div>
                </div>
            }}).collect_view()}
            {move||session.object_marker_stats.get().filter(|_|session.object_layers.get().iter().any(|v|v.visible)).map(|(shown,total)|view!{<div class="feature-inspection" title="Above the 3D budget a deterministic hash of each object ID selects an unbiased sample">{if shown<total{format!("3D: showing {shown} of {total} detections (sampled)")}else{format!("3D: showing all {total} detections")}}</div>})}
            <Show when=move||!session.label_layers.get().is_empty()><button class="plain-button" on:click=move|_|{let labels=session.label_layers.get_untracked();let objects=session.object_layers.get_untracked();if let(Some(label),Some(object))=(labels.first(),objects.first()){session.count_regions(label.summary.name.clone(),object.summary.name.clone())}}>"Count objects by atlas region"</button></Show>
            <Show when=move||!session.region_counts.get().is_empty()><div class="region-counts">{move||session.region_counts.get().into_iter().take(100).map(|row|view!{<div><span>{row.acronym.or(row.name).unwrap_or_else(||format!("ID {}",row.id))}</span><strong>{row.count}</strong></div>}).collect_view()}</div></Show>
            </div>
        </Show>
        <Show when=move||!session.segmentation_trash.get().is_empty()>
            <div class="layer-block"><details><summary>"Segmentation trash"</summary>
                {move||session.segmentation_trash.get().into_iter().map(|entry|{let id=entry.id.clone();view!{<div class="row trash-entry"><span>{format!("{}{}{}",entry.name,if entry.labels{" · labels"}else{""},if entry.objects{" · objects"}else{""})}</span><button class="plain-button" on:click=move|_|session.restore_segmentation(id.clone())>"Restore"</button></div>}}).collect_view()}
            </details></div>
        </Show>
    }
}

#[component]
fn AnnotationControls() -> impl IntoView {
    let session = expect_context::<Session>();
    let expanded = RwSignal::new(false);
    let import_text = RwSignal::new(String::new());
    let roi_choice = RwSignal::new(String::new());
    let active = move || {
        session
            .annotation_layers
            .get()
            .into_iter()
            .find(|layer| Some(layer.id) == session.annotation_layer.get())
    };
    let selected = move || {
        active().and_then(|layer| {
            layer
                .annotations
                .into_iter()
                .find(|item| Some(item.id) == session.selected_annotation.get())
        })
    };
    view! {
        <div class="card-header section-card-header">
            <button class="card-disclosure" aria-label="Show or hide annotation settings" aria-expanded=move||expanded.get().to_string() on:click=move|_|expanded.update(|value|*value=!*value)>{move||if expanded.get(){"▼"}else{"▶"}}</button>
            <h3>"Annotations"</h3>
            <Show when=move||session.annotation_loading.get()>
                <span class="layer-meta busy">{move||session.annotation_loading_count.get().map(|count|format!("drawing {count}…")).unwrap_or_else(||"loading…".into())}</span>
            </Show>
            <button class="plain-button compact-button" on:click=move |_| {
                if let Ok(Some(name)) = window().prompt_with_message_and_default("Name for the new annotation layer", "manual") {
                    let name = name.trim();
                    if !name.is_empty() { session.create_annotation_layer(name.to_string()); }
                }
            }>"New layer"</button>
            <Show when=move||session.annotation_layer.get().is_some()>
                <CardMenu on_delete=Callback::new(move |_|session.remove_annotation_layer())/>
            </Show>
        </div>
        <Show when=move||expanded.get()>
        <Show when=move || !session.annotation_roi_tables.get().is_empty()>
            <div class="row">
                <select aria-label="Stored ROI table" on:change=move |ev| roi_choice.set(event_target_value(&ev))>
                    <option value="">"ROI table…"</option>
                    {move || session.annotation_roi_tables.get().into_iter().map(|table| view! {
                        <option value=table.name.clone() disabled=!table.supported>{format!("{} ({})", table.name, table.backend)}</option>
                    }).collect_view()}
                </select>
                <button class="plain-button" disabled=move || roi_choice.get().is_empty()
                    on:click=move |_| session.import_annotation_roi(roi_choice.get_untracked())>"Import"</button>
            </div>
        </Show>
        <Show when=move || !session.annotation_layers.get().is_empty()>
            <div class="row">
                <select aria-label="Active annotation layer" on:change=move |ev| {
                    session.select_annotation_layer(event_target_value(&ev).parse().ok());
                }>
                    {move || session.annotation_layers.get().into_iter().map(|layer| view! {
                        <option value=layer.id.to_string() prop:selected=move || session.annotation_layer.get() == Some(layer.id)>{layer.name}</option>
                    }).collect_view()}
                </select>
            </div>
            <div class="row">
                <input type="text" class="annotation-name" aria-label="Annotation save target"
                    title="Within this dataset: annotations/<name> preserves all geometry; tables/<name> writes ROI boxes"
                    prop:value=move || active().map(|layer| layer.save_target).unwrap_or_default()
                    on:input=move |ev| {
                        let target = event_target_value(&ev);
                        session.annotation_layers.update(|layers| if let Some(layer) = layers.iter_mut().find(|layer| Some(layer.id) == session.annotation_layer.get_untracked()) { layer.save_target = target; });
                    } />
                <button class="plain-button" on:click=move |_| session.save_annotations()>"Save"</button>
            </div>
            <label class="hint"><input type="checkbox" prop:checked=move || active().is_some_and(|layer| layer.visible)
                on:change=move |ev| session.set_annotation_visibility(event_target_checked(&ev)) />" Show layer"</label>
            <div class="hint">{move || active().map(|layer| format!("{} shapes{}", layer.annotations.len(), if layer.dirty { " • unsaved" } else { "" })).unwrap_or_default()}</div>
            <div class="row">
                <label>"Class" <input type="text" aria-label="Class for new annotations" prop:value=move || session.annotation_class.get()
                    on:input=move |ev| session.annotation_class.set(event_target_value(&ev)) /></label>
            </div>
            <div class="row">
                <label>"Type" <select aria-label="Object type for new annotations" on:change=move |ev| session.annotation_object_type.set(ObjectType::parse(&event_target_value(&ev)))>
                    <option value="annotation">"annotation"</option><option value="detection">"detection"</option>
                    <option value="cell">"cell"</option><option value="tile">"tile"</option><option value="tmaCore">"TMA core"</option>
                </select></label>
                <label><input type="checkbox" prop:checked=move || session.annotation_filled.get()
                    on:change=move |ev| session.annotation_filled.set(event_target_checked(&ev)) />" Fill"</label>
                <label><input type="checkbox" prop:checked=move || session.annotation_color_by_class.get()
                    on:change=move |ev| session.annotation_color_by_class.set(event_target_checked(&ev)) />" Color by class"</label>
            </div>
            <div class="row">
                <label>"Opacity" <input type="number" min="0" max="1" step="0.05" aria-label="Annotation opacity"
                    prop:value=move || session.annotation_opacity.get().to_string()
                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { session.annotation_opacity.set(value.clamp(0.0, 1.0)); } } /></label>
                <label>"Point size" <input type="number" min="2" max="40" step="1" aria-label="Annotation point size"
                    prop:value=move || session.annotation_point_size.get().to_string()
                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { session.annotation_point_size.set(value.clamp(2.0, 40.0)); } } /></label>
                <label>"Z slab" <input type="number" min="0" max="64" step="1" aria-label="Annotation Z slab"
                    prop:value=move || session.annotation_slab.get().to_string()
                    on:change=move |ev| { if let Ok(value) = event_target_value(&ev).parse::<f64>() { session.annotation_slab.set(value.clamp(0.0, 64.0)); } } /></label>
            </div>
            <div class="row">
                <label>"Layer color" <input type="color" aria-label="Annotation layer color" prop:value=move || color_hex(session.annotation_class_color.get())
                    on:input=move |ev| if let Some(color) = parse_color_hex(&event_target_value(&ev)) { session.annotation_class_color.set(color); } /></label>
                <label><input type="checkbox" prop:checked=move || session.annotation_dense_region.get()
                    on:change=move |ev| session.annotation_dense_region.set(event_target_checked(&ev)) />" Dense region"</label>
            </div>
            <div class="row">
                <label>"Line width" <input type="number" min="0" step="0.5" aria-label="Width for new lines"
                    placeholder="geometric" prop:value=move || session.annotation_stroke_width.get().map(|value| value.to_string()).unwrap_or_default()
                    on:change=move |ev| session.annotation_stroke_width.set(event_target_value(&ev).parse::<f64>().ok().filter(|value| *value > 0.0)) /></label>
            </div>
            <div class="row">
                <label><input type="checkbox" prop:checked=move || session.annotation_world_radius.get()
                    on:change=move |ev| session.annotation_world_radius.set(event_target_checked(&ev)) />" World radius"</label>
                <input type="number" min="0.1" step="1" aria-label="Point radius in world pixels" disabled=move || !session.annotation_world_radius.get()
                    prop:value=move || {
                        let class = session.annotation_class.get();
                        session.annotation_class_radii.get().get(&class).copied().unwrap_or(session.annotation_radius.get()).to_string()
                    }
                    on:change=move |ev| { if let Ok(radius) = event_target_value(&ev).parse::<f64>() {
                        let radius = radius.clamp(0.1, 10000.0);
                        let class = session.annotation_class.get_untracked();
                        if class.is_empty() { session.annotation_radius.set(radius); }
                        else { session.annotation_class_radii.update(|radii| { radii.insert(class, radius); }); }
                    } } />
            </div>
            <div class="row">
                <label>"Show class" <select aria-label="Filter annotation class" on:change=move |ev| {
                    let value = event_target_value(&ev);
                    session.annotation_filter.set((value != "__all__").then_some(value));
                }>
                    <option value="__all__">"all"</option>
                    {move || {
                        let mut classes = active().map(|layer| layer.annotations.into_iter().map(|item| item.label).collect::<Vec<_>>()).unwrap_or_default();
                        classes.sort(); classes.dedup();
                        classes.into_iter().map(|class| {
                            let label = if class.is_empty() { "unclassified".to_string() } else { class.clone() };
                            view! { <option value=class>{label}</option> }
                        }).collect_view()
                    }}
                </select></label>
            </div>
            <div class="annotation-list">
                {move || active().map(|layer| qupath::in_tree_order(&layer.annotations).into_iter().take(200).map(|(item, depth)| {
                    let id = item.id;
                    let children = layer.annotations.iter().filter(|candidate| candidate.parent == Some(id)).count();
                    let label = format!("#{} {}{}{}{}", id, item.display_name(),
                        if children > 0 { format!(" ({children} inside)") } else { String::new() },
                        if item.dense_region { " ▨ dense" } else { "" }, if item.locked { " 🔒" } else { "" });
                    view! { <button class="annotation-row" class:active=move || session.selected_annotation.get() == Some(id)
                        style:padding-left=format!("{}px", 8 + depth * 12)
                        on:click=move |_| { session.selected_annotation.set(Some(id)); session.annotation_tool.set(AnnotationTool::Select); }>{label}</button> }
                }).collect_view()).unwrap_or_default()}
            </div>
            <Show when=move || selected().is_some()>
                <div class="annotation-edit">
                    <label>"Name" <input type="text" aria-label="Selected annotation name" prop:value=move || selected().and_then(|item| item.name).unwrap_or_default()
                        on:change=move |ev| { let name = event_target_value(&ev); session.edit_selected_annotation(|item| item.name = (!name.is_empty()).then_some(name)); } /></label>
                    <label>"Class" <input type="text" aria-label="Selected annotation class" prop:value=move || selected().map(|item| item.label).unwrap_or_default()
                        on:change=move |ev| { let class = event_target_value(&ev); session.edit_selected_annotation(|item| item.label = class); } /></label>
                    <label><input type="checkbox" prop:checked=move || selected().is_some_and(|item| item.locked)
                        on:change=move |ev| { let locked = event_target_checked(&ev); session.edit_selected_annotation(|item| item.locked = locked); } />" Locked"</label>
                    <label>"Object type" <select aria-label="Selected object type" prop:value=move || selected().map(|item| item.object_type.as_str()).unwrap_or("annotation")
                        on:change=move |ev| { let kind = ObjectType::parse(&event_target_value(&ev)); session.edit_selected_annotation(|item| item.object_type = kind); }>
                        <option value="annotation">"annotation"</option><option value="detection">"detection"</option>
                        <option value="cell">"cell"</option><option value="tile">"tile"</option><option value="tmaCore">"TMA core"</option>
                    </select></label>
                    <label>"Color" <input type="color" aria-label="Selected annotation color" prop:value=move || color_hex(selected().and_then(|item| item.color).unwrap_or([255, 216, 72]))
                        on:change=move |ev| { if let Some(color) = parse_color_hex(&event_target_value(&ev)) { session.edit_selected_annotation(|item| item.color = Some(color)); } } /></label>
                    <label>"Stroke width" <input type="number" min="0" step="0.5" aria-label="Selected stroke width" placeholder="geometric"
                        prop:value=move || selected().and_then(|item| item.stroke_width).map(|value| value.to_string()).unwrap_or_default()
                        on:change=move |ev| { let width = event_target_value(&ev).parse::<f64>().ok().filter(|value| *value > 0.0); session.edit_selected_annotation(|item| item.stroke_width = width); } /></label>
                    <label>"Z start" <input type="number" min="0" step="1" aria-label="Selected Z plane" prop:value=move || selected().map(|item| item.plane.z.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(z) = event_target_value(&ev).parse::<i32>() { session.edit_selected_annotation(|item| item.plane.z = z.max(0)); } } /></label>
                    <label>"Z span" <input type="number" min="0" step="1" aria-label="Selected Z extent" prop:value=move || selected().map(|item| item.z_extent.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(span) = event_target_value(&ev).parse::<u32>() { session.edit_selected_annotation(|item| item.z_extent = span); } } /></label>
                    <label>"T span" <input type="number" min="0" step="1" aria-label="Selected time extent" prop:value=move || selected().map(|item| item.t_extent.to_string()).unwrap_or_default()
                        on:change=move |ev| { if let Ok(span) = event_target_value(&ev).parse::<u32>() { session.edit_selected_annotation(|item| item.t_extent = span); } } /></label>
                    <label><input type="checkbox" prop:checked=move || selected().is_some_and(|item| item.dense_region)
                        on:change=move |ev| { let dense = event_target_checked(&ev); session.edit_selected_annotation(|item| item.dense_region = dense); } />" Dense region"</label>
                    <div class="row">
                        <button class="plain-button" on:click=move |_| if let Some(id) = session.selected_annotation.get_untracked() { session.annotation_action(format!("{id}/detach")); }>"Detach"</button>
                        <button class="plain-button" on:click=move |_| if let Some(id) = session.selected_annotation.get_untracked() { session.delete_annotation(id); }>"Delete"</button>
                    </div>
                </div>
            </Show>
            <div class="row">
                <button class="plain-button" on:click=move |_| session.annotation_action("renest".into())>"Renest"</button>
                <a class="plain-button" href=move || {
                    let (Some(dataset), Some(layer)) = (session.dataset.get(), session.annotation_layer.get()) else { return "#".into() };
                    format!("{}/geojson", annotation_layer_url(&session.origin.get(), &dataset, layer))
                } download="annotations.geojson">"Export GeoJSON"</a>
            </div>
            <button class="plain-button" title="Save physical bounding boxes in an ngio CSV ROI table. Non-box shapes are flattened and counted in the status line."
                on:click=move |_| session.save_annotation_roi()>"Export ROI table (boxes)"</button>
            <details>
                <summary>"Import GeoJSON"</summary>
                <input type="file" accept=".geojson,application/geo+json,application/json" aria-label="Choose GeoJSON file"
                    on:change=move |ev| {
                        let file = ev.target().and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
                            .and_then(|input| input.files()).and_then(|files| files.get(0));
                        if let Some(file) = file {
                            spawn_local(async move {
                                match wasm_bindgen_futures::JsFuture::from(file.text()).await {
                                    Ok(value) => if let Some(text) = value.as_string() { import_text.set(text); },
                                    Err(error) => session.fail(format!("read GeoJSON file: {}", js_error(error))),
                                }
                            });
                        }
                    } />
                <textarea aria-label="GeoJSON to import" prop:value=move || import_text.get() on:input=move |ev| import_text.set(event_target_value(&ev))></textarea>
                <button class="plain-button" disabled=move || import_text.get().is_empty()
                    on:click=move |_| session.import_annotations(import_text.get_untracked())>"Replace layer"</button>
            </details>
        </Show>
        </Show>
    }
}

/// "Build pyramid" for a dataset whose storage the viewer refuses: submits
/// `dataset.build-pyramid`, shows its progress in place, and the session reopens the dataset
/// when it succeeds. Offered only when the server lists the job definition (it lists only what
/// the signed-in user may submit), and the wording follows what the job can and cannot fix.
#[component]
fn BuildPyramidAction(dataset: String) -> impl IntoView {
    let session = expect_context::<Session>();
    let dataset = StoredValue::new(dataset);
    let available = move || {
        session
            .job_definitions
            .get()
            .iter()
            .any(|definition| definition.id == BUILD_PYRAMID_DEFINITION)
    };
    view! {
        <Show when=available>
            {move || {
                let target = dataset.get_value();
                let job = session.pyramid_job.get().filter(|job| job.dataset == target);
                let has_levels = session
                    .layers
                    .get()
                    .first()
                    .and_then(|layer| layer.storage.clone())
                    .is_some_and(|storage| storage.pyramid);
                match job {
                    Some(job) if job.id.is_empty() || !job.state.terminal() => {
                        let id = job.id.clone();
                        let percent = job
                            .percent
                            .map(|value| format!(" {:.0}%", value * 100.0))
                            .unwrap_or_default();
                        view! {
                            <div class="build-pyramid busy-state" on:pointerdown=|ev: web_sys::PointerEvent| ev.stop_propagation()>
                                <span class="busy">"●"</span>
                                <span>{format!("Building pyramid ({}){percent} · {}", job_state_name(job.state), job.message)}</span>
                                <Show when={let id = id.clone(); move || !id.is_empty()}>
                                    <button class="plain-button" on:click={
                                        let id = id.clone();
                                        move |_| {
                                            session.workspace_page.set(WorkspacePage::Jobs);
                                            session.select_job(id.clone());
                                        }
                                    }>"Show job"</button>
                                </Show>
                            </div>
                        }
                        .into_any()
                    }
                    other => {
                        let failure = other.map(|job| {
                            format!("Pyramid build {}: {}", job_state_name(job.state), job.message)
                        });
                        let hint = if has_levels {
                            "Adds coarser levels with page-sized, unsharded chunks after the existing ones, in the background. The existing levels stay as they are, so 3D uses only the new coarser levels; full-resolution 3D still needs the store rechunked."
                        } else {
                            "Writes coarser levels with page-sized, unsharded chunks into this dataset, in the background. Existing data is not changed; the view reloads when the job finishes."
                        };
                        view! {
                            <div class="build-pyramid" on:pointerdown=|ev: web_sys::PointerEvent| ev.stop_propagation()>
                                {failure.map(|failure| view! { <div class="error">{failure}</div> })}
                                <button class="accent-button" title=hint on:click=move |_| session.build_pyramid_job(dataset.get_value())>
                                    {if has_levels { "Add pyramid levels" } else { "Build pyramid" }}
                                </button>
                                <span class="hint">{hint}</span>
                            </div>
                        }
                        .into_any()
                    }
                }
            }}
        </Show>
    }
}

#[component]
fn LayerCard(layer: LayerChannelSummary, dataset: Option<String>) -> impl IntoView {
    let session = expect_context::<Session>();
    let layer_id = layer.layer_id;
    let display_name = if layer.name == "OME-Zarr level 0" {
        "OME-Zarr image".to_owned()
    } else {
        layer.name.clone()
    };
    let count = layer.channels.len();
    let storage = layer.storage.clone();
    let storage_info = storage.clone();
    let expanded = RwSignal::new(true);
    let metadata_open = RwSignal::new(false);
    let metadata_dataset = dataset.clone();
    view! {
        <div class="feature-card image-layer-card">
            <div class="card-header">
                <button class="card-disclosure" aria-label="Show or hide image layer settings"
                    aria-expanded=move || expanded.get().to_string()
                    on:click=move |_| expanded.update(|value| *value = !*value)>
                    {move || if expanded.get() { "▼" } else { "▶" }}
                </button>
                <label class="card-title" title=format!("{} — untick to hide the image and show overlays alone", display_name)>
                    <input type="checkbox" prop:checked=layer.visible
                        on:change=move |ev| session.set_layer_visible(layer_id, event_target_checked(&ev))/>
                    {display_name.clone()}
                </label>
                {(!layer.visible).then(|| view! { <span class="layer-meta">"hidden"</span> })}
                <details class="card-menu layer-info-menu">
                    <summary aria-label="Image layer information" title="Image layer information">"…"</summary>
                    <div class="card-menu-popover layer-info-popover">
                        {dataset.clone().map(|_| view! { <button class="plain-button" on:click=move |_| metadata_open.set(true)>"Edit metadata…"</button> })}
                        <strong>{format!("{count} channels")}</strong>
                        {storage_info.map(|storage| view! {
                            <div>{storage.summary()}</div>
                            <div>{format!("level 0 {}×{}×{}", storage.level0_shape_zyx[0], storage.level0_shape_zyx[1], storage.level0_shape_zyx[2])}</div>
                            <div>{format!("coarsest {}×{}×{} (z×y×x)", storage.coarsest_shape_zyx[0], storage.coarsest_shape_zyx[1], storage.coarsest_shape_zyx[2])}</div>
                            <div>{format!("finest usable 3D level: {}", storage.finest_3d_level.map(|level| level.to_string()).unwrap_or_else(|| "none".into()))}</div>
                        })}
                    </div>
                </details>
            </div>
            {storage.as_ref().map(|storage| {
                let problems = [storage.three_d_error.clone(), storage.two_d_error.clone()];
                view! {
                    {problems.iter().flatten().map(|problem| view! { <div class="error storage-problem">{problem.clone()}</div> }).collect_view()}
                    {dataset.clone().filter(|_| problems.iter().any(Option::is_some)).map(|dataset| view! { <BuildPyramidAction dataset=dataset/> })}
                    {storage.three_d_warning.clone().map(|warning| view! { <div class="hint storage-problem">{warning}</div> })}
                }
            })}
            <div class="card-content image-layer-content" class:hidden=move || !expanded.get()>
                {layer.channels.into_iter().map(|channel| view! { <ChannelRow layer_id=layer_id channel=channel/> }).collect_view()}
            </div>
            {metadata_dataset.map(|dataset| view! { <ImageMetadataEditor dataset=dataset open=metadata_open/> })}
        </div>
    }
}

#[derive(Clone)]
struct MetadataDraftRow {
    key: String,
    kind: String,
    value: String,
    display_name: String,
    unit: String,
}

fn metadata_draft(key: String, property: ImageMetadataProperty) -> MetadataDraftRow {
    let (kind, value, display_name, unit) = match property {
        ImageMetadataProperty::Categorical {
            value,
            display_name,
            unit,
            ..
        } => ("categorical", value, display_name, unit),
        ImageMetadataProperty::String {
            value,
            display_name,
            unit,
            ..
        } => ("string", value, display_name, unit),
        ImageMetadataProperty::Boolean {
            value,
            display_name,
            unit,
            ..
        } => ("boolean", value.to_string(), display_name, unit),
        ImageMetadataProperty::Integer {
            value,
            display_name,
            unit,
            ..
        } => ("integer", value.to_string(), display_name, unit),
        ImageMetadataProperty::Float {
            value,
            display_name,
            unit,
            ..
        } => ("float", value.to_string(), display_name, unit),
    };
    MetadataDraftRow {
        key,
        kind: kind.into(),
        value,
        display_name: display_name.unwrap_or_default(),
        unit: unit.unwrap_or_default(),
    }
}

fn metadata_property(row: &MetadataDraftRow) -> Result<ImageMetadataProperty, String> {
    let display_name =
        (!row.display_name.trim().is_empty()).then(|| row.display_name.trim().to_owned());
    let unit = (!row.unit.trim().is_empty()).then(|| row.unit.trim().to_owned());
    let common = || (display_name.clone(), unit.clone(), None);
    Ok(match row.kind.as_str() {
        "categorical" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Categorical {
                value: row.value.clone(),
                display_name,
                unit,
                description,
            }
        }
        "string" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::String {
                value: row.value.clone(),
                display_name,
                unit,
                description,
            }
        }
        "boolean" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Boolean {
                value: row
                    .value
                    .parse()
                    .map_err(|_| format!("{} must be true or false", row.key))?,
                display_name,
                unit,
                description,
            }
        }
        "integer" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Integer {
                value: row
                    .value
                    .parse()
                    .map_err(|_| format!("{} must be an integer", row.key))?,
                display_name,
                unit,
                description,
            }
        }
        "float" => {
            let (display_name, unit, description) = common();
            ImageMetadataProperty::Float {
                value: row
                    .value
                    .parse()
                    .map_err(|_| format!("{} must be a number", row.key))?,
                display_name,
                unit,
                description,
            }
        }
        _ => return Err(format!("unknown metadata type {}", row.kind)),
    })
}

fn metadata_property_text(property: &ImageMetadataProperty) -> String {
    match property {
        ImageMetadataProperty::Categorical { value, .. }
        | ImageMetadataProperty::String { value, .. } => value.clone(),
        ImageMetadataProperty::Boolean { value, .. } => value.to_string(),
        ImageMetadataProperty::Integer { value, .. } => value.to_string(),
        ImageMetadataProperty::Float { value, .. } => value.to_string(),
    }
}

#[component]
fn ImageMetadataEditor(dataset: String, open: RwSignal<bool>) -> impl IntoView {
    let session = expect_context::<Session>();
    let snapshot = RwSignal::new(None::<DatasetImageMetadata>);
    let rows = RwSignal::new(Vec::<MetadataDraftRow>::new());
    let error = RwSignal::new(None::<String>);
    let loaded = RwSignal::new(false);
    let dataset = StoredValue::new(dataset);
    Effect::new(move |_| {
        if !open.get() || loaded.get_untracked() {
            return;
        }
        loaded.set(true);
        let url = dataset_metadata_url(&session.origin.get_untracked(), &dataset.get_value());
        spawn_local(async move {
            match get_json::<DatasetImageMetadata>(&url).await {
                Ok(value) => {
                    rows.set(
                        value
                            .document
                            .properties
                            .clone()
                            .into_iter()
                            .map(|(key, property)| metadata_draft(key, property))
                            .collect(),
                    );
                    snapshot.set(Some(value));
                }
                Err(message) => error.set(Some(message)),
            }
        });
    });
    view! {
        <Show when=move || open.get()>
            <div class="modal-backdrop" on:pointerdown=move |_| open.set(false)>
                <section class="metadata-dialog" on:pointerdown=|event: web_sys::PointerEvent| event.stop_propagation()>
                    <header><h3>"Image metadata"</h3><button class="plain-button" on:click=move |_| open.set(false)>"Close"</button></header>
                    {move || error.get().map(|message| view! { <div class="error">{message}</div> })}
                    <div class="metadata-table">
                        <div class="metadata-heading"><b>"Key"</b><b>"Type"</b><b>"Value"</b><b>"Name"</b><b>"Unit"</b><span></span></div>
                        {move || rows.get().into_iter().enumerate().map(|(index, row)| view! {
                            <div class="metadata-row">
                                <input value=row.key on:input=move |event| rows.update(|rows| rows[index].key = event_target_value(&event))/>
                                <select on:change=move |event| rows.update(|rows| rows[index].kind = event_target_value(&event))>
                                    {(["categorical", "string", "boolean", "integer", "float"]).into_iter().map(|kind| view! { <option value=kind selected=row.kind == kind>{kind}</option> }).collect_view()}
                                </select>
                                <input value=row.value on:input=move |event| rows.update(|rows| rows[index].value = event_target_value(&event))/>
                                <input value=row.display_name on:input=move |event| rows.update(|rows| rows[index].display_name = event_target_value(&event))/>
                                <input value=row.unit on:input=move |event| rows.update(|rows| rows[index].unit = event_target_value(&event))/>
                                <button class="plain-button" title="Delete property" on:click=move |_| rows.update(|rows| { rows.remove(index); })>"×"</button>
                            </div>
                        }).collect_view()}
                    </div>
                    <footer>
                        <button class="plain-button" on:click=move |_| rows.update(|rows| rows.push(MetadataDraftRow { key: String::new(), kind: "categorical".into(), value: String::new(), display_name: String::new(), unit: String::new() }))>"Add property"</button>
                        <button class="accent-button" disabled=move || snapshot.get().is_none() on:click=move |_| {
                            let Some(current) = snapshot.get_untracked() else { return; };
                            let result = rows.get_untracked().into_iter().map(|row| Ok((row.key.trim().to_owned(), metadata_property(&row)?))).collect::<Result<std::collections::BTreeMap<_, _>, String>>();
                            match result {
                                Err(message) => error.set(Some(message)),
                                Ok(properties) => {
                                    if properties == current.document.properties {
                                        open.set(false);
                                        return;
                                    }
                                    let request = ReplaceImageMetadataRequest { expected_revision: current.revision, document: ImageMetadataDocument { schema_version: newvolim_protocol::IMAGE_METADATA_SCHEMA_VERSION, properties, provenance: Some(newvolim_protocol::ImageMetadataProvenance { writer: "rozt".into(), updated_at_ms: js_sys::Date::now() as u64 }) } };
                                    let url = dataset_metadata_url(&session.origin.get_untracked(), &dataset.get_value());
                                    spawn_local(async move { match put_json::<DatasetImageMetadata, _>(&url, &request).await { Ok(value) => { snapshot.set(Some(value)); error.set(None); open.set(false); }, Err(message) => error.set(Some(message)) } });
                                }
                            }
                        }>"Save"</button>
                    </footer>
                </section>
            </div>
        </Show>
    }
}

fn contrast_pointer_value(ev: &web_sys::PointerEvent, bound: f64) -> Option<f64> {
    let target = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let rect = target.get_bounding_client_rect();
    // Native range thumbs travel between their half-widths rather than the element's outer edges.
    let thumb_radius = 7.0_f64.min(rect.width() * 0.5);
    let travel = (rect.width() - 2.0 * thumb_radius).max(1.0);
    let fraction = ((ev.client_x() as f64 - rect.left() - thumb_radius) / travel).clamp(0.0, 1.0);
    Some((fraction * bound).round())
}

fn set_contrast_endpoint(window: RwSignal<[f64; 2]>, value: f64, endpoint: usize) {
    window.update(|current| {
        if endpoint == 0 {
            current[0] = value.min(current[1] - 1.0).max(0.0);
        } else {
            current[1] = value.max(current[0] + 1.0);
        }
    });
}

fn rgb_to_hsv(rgb: [u8; 3]) -> [f64; 3] {
    let [red, green, blue] = rgb.map(|value| f64::from(value) / 255.0);
    let maximum = red.max(green).max(blue);
    let minimum = red.min(green).min(blue);
    let delta = maximum - minimum;
    let hue = if delta == 0.0 {
        0.0
    } else if maximum == red {
        60.0 * ((green - blue) / delta).rem_euclid(6.0)
    } else if maximum == green {
        60.0 * ((blue - red) / delta + 2.0)
    } else {
        60.0 * ((red - green) / delta + 4.0)
    };
    [
        hue,
        if maximum == 0.0 { 0.0 } else { delta / maximum },
        maximum,
    ]
}

fn hsv_to_rgb([hue, saturation, value]: [f64; 3]) -> [u8; 3] {
    let chroma = value * saturation;
    let sector = hue.rem_euclid(360.0) / 60.0;
    let secondary = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());
    let [red, green, blue] = match sector.floor() as u8 {
        0 => [chroma, secondary, 0.0],
        1 => [secondary, chroma, 0.0],
        2 => [0.0, chroma, secondary],
        3 => [0.0, secondary, chroma],
        4 => [secondary, 0.0, chroma],
        _ => [chroma, 0.0, secondary],
    };
    let offset = value - chroma;
    [red, green, blue].map(|component| ((component + offset) * 255.0).round() as u8)
}

fn color_pointer_fraction(ev: &web_sys::PointerEvent) -> Option<[f64; 2]> {
    let target = ev.current_target()?.dyn_into::<web_sys::Element>().ok()?;
    let rect = target.get_bounding_client_rect();
    Some([
        ((f64::from(ev.client_x()) - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0),
        ((f64::from(ev.client_y()) - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0),
    ])
}

#[component]
fn ChannelColorPicker(
    label: String,
    state: RwSignal<ChannelStateInput>,
    commit: Callback<()>,
) -> impl IntoView {
    let initial = rgb_to_hsv(state.get_untracked().color_srgb);
    let hue = RwSignal::new(initial[0]);
    let saturation = RwSignal::new(initial[1]);
    let value = RwSignal::new(initial[2]);
    let sv_drag = StoredValue::new(false);
    let hue_drag = StoredValue::new(false);
    let sync_color = move || {
        state.update(|current| {
            current.color_srgb = hsv_to_rgb([
                hue.get_untracked(),
                saturation.get_untracked(),
                value.get_untracked(),
            ]);
        });
    };
    let update_sv = move |ev: &web_sys::PointerEvent| {
        if let Some([x, y]) = color_pointer_fraction(ev) {
            saturation.set(x);
            value.set(1.0 - y);
            sync_color();
        }
    };
    let update_hue = move |ev: &web_sys::PointerEvent| {
        if let Some([x, _]) = color_pointer_fraction(ev) {
            hue.set(x * 360.0);
            sync_color();
        }
    };
    view! {
        <details class="channel-color-control">
            <summary aria-label=format!("Choose color for {label}") title="Channel color">
                <span class="channel-color-swatch"
                    style:background-color=move || color_hex(state.get().color_srgb)></span>
            </summary>
            <div class="channel-color-popup">
                <div class="channel-color-sv"
                    style:background-color=move || format!("hsl({} 100% 50%)", hue.get())
                    on:pointerdown=move |ev: web_sys::PointerEvent| {
                        if ev.button() == 0 {
                            sv_drag.set_value(true);
                            update_sv(&ev);
                            if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) {
                                let _ = target.set_pointer_capture(ev.pointer_id());
                            }
                            ev.prevent_default();
                        }
                    }
                    on:pointermove=move |ev: web_sys::PointerEvent| {
                        if sv_drag.get_value() && ev.buttons() & 1 != 0 { update_sv(&ev); }
                    }
                    on:pointerup=move |ev: web_sys::PointerEvent| {
                        if sv_drag.get_value() { update_sv(&ev); commit.run(()); }
                        sv_drag.set_value(false);
                    }
                    on:pointercancel=move |_| sv_drag.set_value(false)>
                    <span class="channel-color-sv-cursor"
                        style:left=move || format!("{}%", saturation.get() * 100.0)
                        style:top=move || format!("{}%", (1.0 - value.get()) * 100.0)></span>
                </div>
                <div class="channel-color-hue"
                    on:pointerdown=move |ev: web_sys::PointerEvent| {
                        if ev.button() == 0 {
                            hue_drag.set_value(true);
                            update_hue(&ev);
                            if let Some(target) = ev.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) {
                                let _ = target.set_pointer_capture(ev.pointer_id());
                            }
                            ev.prevent_default();
                        }
                    }
                    on:pointermove=move |ev: web_sys::PointerEvent| {
                        if hue_drag.get_value() && ev.buttons() & 1 != 0 { update_hue(&ev); }
                    }
                    on:pointerup=move |ev: web_sys::PointerEvent| {
                        if hue_drag.get_value() { update_hue(&ev); commit.run(()); }
                        hue_drag.set_value(false);
                    }
                    on:pointercancel=move |_| hue_drag.set_value(false)>
                    <span class="channel-color-hue-cursor"
                        style:left=move || format!("{}%", hue.get() / 3.6)></span>
                </div>
                <div class="channel-color-fields">
                    <span class="channel-color-preview"
                        style:background-color=move || color_hex(state.get().color_srgb)></span>
                    <input aria-label="Hex channel color" maxlength="7"
                        prop:value=move || color_hex(state.get().color_srgb)
                        on:change=move |ev| {
                            if let Some(rgb) = parse_color_hex(&event_target_value(&ev)) {
                                let hsv = rgb_to_hsv(rgb);
                                hue.set(hsv[0]); saturation.set(hsv[1]); value.set(hsv[2]);
                                state.update(|current| current.color_srgb = rgb);
                                commit.run(());
                            }
                        }/>
                    <button title="Reverse the channel intensity transfer"
                        class:active=move || state.get().inverted
                        on:click=move |_| {
                            state.update(|current| current.inverted = !current.inverted);
                            commit.run(());
                        }>
                        {move || if state.get().inverted { "Inverted" } else { "Invert" }}
                    </button>
                </div>
            </div>
        </details>
    }
}

#[component]
fn ContrastRange(
    label: &'static str,
    window: RwSignal<[f64; 2]>,
    bound: f64,
    commit: Callback<[f64; 2]>,
) -> impl IntoView {
    let drag = StoredValue::new(None::<usize>);
    let on_down = move |ev: web_sys::PointerEvent| {
        if ev.button() != 0 {
            return;
        }
        let Some(value) = contrast_pointer_value(&ev, bound) else {
            return;
        };
        let current = window.get_untracked();
        let endpoint = usize::from((value - current[0]).abs() > (value - current[1]).abs());
        drag.set_value(Some(endpoint));
        set_contrast_endpoint(window, value, endpoint);
        if let Some(target) = ev
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        {
            let _ = target.set_pointer_capture(ev.pointer_id());
        }
        ev.prevent_default();
    };
    let on_move = move |ev: web_sys::PointerEvent| {
        let Some(endpoint) = drag.get_value() else {
            return;
        };
        if ev.buttons() & 1 == 0 {
            drag.set_value(None);
            return;
        }
        if let Some(value) = contrast_pointer_value(&ev, bound) {
            set_contrast_endpoint(window, value, endpoint);
        }
    };
    let finish = move |_: web_sys::PointerEvent| {
        if drag.get_value().is_some() {
            commit.run(window.get_untracked());
        }
        drag.set_value(None);
    };
    let input = move |ev: web_sys::Event, endpoint: usize| {
        if let Ok(value) = event_target_value(&ev).parse::<f64>() {
            set_contrast_endpoint(window, value, endpoint);
            commit.run(window.get_untracked());
        }
    };
    view! {
        <div class="slider-row contrast-row compact">
            <span>{label}</span>
            <div class="dual-range" on:pointerdown=on_down on:pointermove=on_move
                on:pointerup=finish on:pointercancel=finish>
                <input type="range" class="min" aria-label=format!("{label} black point")
                    min="0" max=bound.to_string() step="1"
                    prop:value=move || window.get()[0].to_string()
                    on:input=move |ev| input(ev, 0)/>
                <input type="range" class="max" aria-label=format!("{label} white point")
                    min="0" max=bound.to_string() step="1"
                    prop:value=move || window.get()[1].to_string()
                    on:input=move |ev| input(ev, 1)/>
            </div>
            <span class="slider-value contrast-value">{move || {
                let [start, end] = window.get();
                format!("{start:.0}–{end:.0}")
            }}</span>
        </div>
    }
}

#[component]
fn ChannelRow(layer_id: u64, channel: ChannelSummary) -> impl IntoView {
    let session = expect_context::<Session>();
    let index = channel.source_index;
    let channel_name = channel
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Channel {}", index + 1));
    let state = RwSignal::new(channel.to_input());
    let slice_window = RwSignal::new(
        session
            .slice_windows
            .get_untracked()
            .get(&(layer_id, index))
            .copied()
            .unwrap_or([channel.window_start, channel.window_end]),
    );
    // Use the conventional integer range enclosing the current window. Keeping 255 and 65535
    // exact matters: doubling a padded endpoint put a dtype-wide window halfway along its track.
    let bound = {
        let top = state.get_untracked().window_end.max(1.0);
        if top <= 255.0 {
            255.0
        } else if top <= 4_095.0 {
            4_095.0
        } else if top <= 65_535.0 {
            65_535.0
        } else {
            top
        }
    };
    let send = move || session.set_channel(layer_id, index, state.get_untracked());
    let commit_slice =
        Callback::new(move |window: [f64; 2]| session.set_slice_window(layer_id, index, window));
    view! {
        <div class="image-channel-control">
            <div class="channel-header">
                <input
                    type="checkbox"
                    prop:checked=move || state.get().enabled
                    on:change=move |ev| { state.update(|s| s.enabled = event_target_checked(&ev)); send(); }
                />
                <span class="channel-name" title=channel_name.clone()>{channel_name.clone()}</span>
                <ChannelColorPicker label=channel_name.clone() state=state commit=Callback::new(move |_| send())/>
            </div>
            <Show when=move || state.get().enabled>
                <ContrastRange label="Contrast" window=slice_window bound=bound commit=commit_slice/>
                <div class="slider-row channel-opacity-row">
                    <span>"Opacity"</span>
                    <input
                        type="range"
                        min="0"
                        max="100"
                        step="1"
                        prop:value=move || ((state.get().opacity * 100.0).round() as i32).to_string()
                        on:input=move |ev| {
                            if let Ok(value) = event_target_value(&ev).parse::<f32>() {
                                state.update(|s| s.opacity = (value / 100.0).clamp(0.0, 1.0));
                                send();
                            }
                        }
                    />
                    <Show when=move || session.voxel_shape.get().is_some_and(|shape| shape[2] > 1)>
                        <label class="channel-volume-toggle" title="Include this channel in the 3D volume">
                            <span>"3D"</span>
                            <input type="checkbox"
                                prop:checked=move || !session.volume_channel_exclusions.get().contains(&(layer_id, index))
                                on:change=move |ev| session.set_volume_channel_enabled(layer_id, index, event_target_checked(&ev))/>
                        </label>
                    </Show>
                </div>
            </Show>
        </div>
    }
}
