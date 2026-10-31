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

use futures::StreamExt;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    BinaryRenderVolume, BinarySetVolumeScene, BinaryVolumeFrame, BuildCollectionJob,
    BuildPyramidJob, CellposeJob, ConvertOmeZarrJob, JobDefinition, JobProjectionEvent,
    RegisterMergeJob, RenderMovieJob, SamWholeImageJob, StardistJob, TrainSamDecoderJob,
    VolumeScene,
};
use newvolim_scene::qupath::{self, Annotation, Geometry, ObjectType, Plane as AnnotationPlane};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::api;
use crate::api::*;
use crate::catalog::{
    CatalogProjection, CatalogQuery, CatalogRowKind, CatalogStore, CatalogTreeState,
    MetadataOperator, MetadataPredicate,
};
use crate::catalog_choices::{
    catalog_job_definition, image_dataset_choices, job_kind_for_definition,
    selected_image_dataset_ids,
};
use crate::cube::CubeView;
use crate::dataset_workspace::{DatasetCommand, DatasetWorkspaceIdentity};
use crate::lifecycle::{CancellationToken, RequestToken, ResourceLifecycle, ResourcePhase};
use crate::navigation::{VoxelFocus, VoxelIndex};
use crate::request_store::{AnalysisQueryKey, AnalysisStore, PlateDisplayKey};
use crate::resource_cache::{FetchClaim, PinGuard, ResourceCache};
use crate::tab_workspace::{MetadataPart, TabWorkspaceStore, WorkspaceToken};
use crate::workspace_route::{WorkspacePage, WorkspaceRoute};

mod image_group;
use image_group::ImageGroupControls;
mod catalog_view_store;
use catalog_view_store::CatalogViewStore;
mod placement_store;
mod plate_store;
use placement_store::PlacementDomainStore;
use plate_store::{PlateDisplayMode, PlateDomainStore};
mod route_store;
use route_store::RouteStore;
mod dataset_workspace;
mod feature_store;
use dataset_workspace::DatasetWorkspace;
use feature_store::FeatureDomainStore;
mod annotation_store;
use annotation_store::{AnnotationCommand, AnnotationDomainStore};
mod render_store;
use render_store::{PaneRenderSession, RenderStore};
mod analysis_store;
use analysis_store::AnalysisDomainStore;
mod segmentation_store;
use segmentation_store::SegmentationDomainStore;
mod measurement_store;
use measurement_store::MeasurementDomainStore;
mod presentation_store;
use presentation_store::PresentationDomainStore;
mod job_store;
use job_store::{JobStore, PendingJobSubmission};
mod instance_overlays;
use instance_overlays::{InstanceOverlayPlane, InstanceOverlaysControl};
mod annotation_editors;
mod instance_annotations;
mod vessel_tracing;
use instance_annotations::{AnnotationSourceControl, PeerAnnotations};
mod placement;
use placement::{effective_placement, PlacementControls};
mod surface_controls;
use surface_controls::SurfaceControls;
mod proofread;
mod ribbon;
mod tracking_view;
use crate::overlay_colors::assign_distinct_colors;
use crate::plane_mapping::PlaneLayerMapping;
use proofread::{ProofContext, ProofreadState};
use ribbon::Ribbon;
use tracking_view::{
    is_identity_column, GateScopeControls, LineagePanel, SeriesState, TimeSeriesPanel, TrackScope,
    TrackSelection, TrackingControls, TrailSettings,
};

const MAX_FRAME_SIDE: u32 = 4096;
const MIN_VOLUME_ZOOM: f32 = 0.25;
// Continuous pointer movement keeps replacing the preview request. Once input stops, start the
// sharp server frame promptly; 180 ms made an otherwise-fast Palace frame feel sluggish.
const INTERACTION_SETTLE_MS: u32 = 110;
// Keep moving-frame service below one 60 Hz browser interval. A 30 ms target let slow motion
// increase preview resolution until fast pointer input crossed the renderer's service rate; most
// replies were then superseded and rotation appeared to hit a sudden frame-rate cliff. Settled
// frames restore full resolution 110 ms after input stops, so transient resolution is preferable
// to camera lag.
/// End-to-end service target for moving-camera frames. About 75 ms keeps interaction in the
/// requested 10--15 fps band without forcing every dataset to the minimum resolution. The
/// controller includes server, transport and browser presentation time; settled frames remain
/// full resolution regardless of this profile.
const INTERACTION_TARGET_MS: f64 = 75.0;
const INTERACTION_SCALE_RANGE: (f64, f64) = (0.20, 0.75);
const INTERACTION_SCALE_BUCKETS: [f64; 6] = [0.20, 0.25, 1.0 / 3.0, 0.50, 2.0 / 3.0, 0.75];
/// One fifth of the old logarithmic 1.1× wheel step. Five detents now produce approximately the
/// zoom change one detent produced before, while reciprocal in/out steps still cancel cleanly.
const VOLUME_WHEEL_ZOOM_FACTOR: f32 = 1.019_244_9;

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
    /// `plane-webgl.js`: typed source tiles, LUT/compositing and persistent texture LRU.
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = draw, catch)]
    fn plane_webgl_draw(
        canvas: &web_sys::HtmlCanvasElement,
        width: u32,
        height: u32,
        tiles: js_sys::Array,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = ["window", "newvolimPlaneWebGl"], js_name = hasTexture)]
    fn plane_webgl_has_texture(canvas: &web_sys::HtmlCanvasElement, key: &str) -> bool;
}

/// The chunk cache the browser renderer keeps across camera moves: 64 M words, 256 MiB.
const CHUNK_CACHE_WORDS: usize = 64 * 1024 * 1024;
const RAW_CHUNK_CACHE_BYTES: usize = 256 * 1024 * 1024;
// Start with four centre-first fragments so a cold pane obtains useful pixels promptly, then
// amortize HTTP/session/packing overhead over a larger bulk request. A fixed tiny batch made a
// 50-chunk side plane pay the route overhead 13 times; a fixed large batch delayed first paint.
const RAW_FIRST_BATCH_CHUNKS: usize = 4;
const RAW_BULK_BATCH_CHUNKS: usize = 64;
/// Chunks per request to the chunk route (the server's bound).
const CHUNKS_PER_REQUEST: usize = 256;
/// Coalesce wheel/pan bursts before starting immutable chunk I/O. Cached tiles are still drawn
/// immediately; only a generation which remains current may create new server work.
const PLANE_FETCH_SETTLE_MS: u32 = 12;
const LABEL_TILE_CACHE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SourcePlanLayerKey {
    layer_id: u64,
    instance_id: String,
    dataset_id: String,
    source_revision: String,
    rotation_xyzw: [u64; 4],
    translation_xyz: [u64; 3],
    /// Display-neutral source manifests contain all channels. Presentation settings deliberately
    /// do not participate in this key so WebGL-only LUT changes remain network-free.
    channels: Vec<usize>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct SourcePlanKey {
    origin: String,
    dataset: String,
    source_revision: String,
    timepoint: u32,
    levels: Vec<u32>,
    layers: Vec<SourcePlanLayerKey>,
}

impl SourcePlanKey {
    fn new(
        origin: &str,
        dataset: &str,
        source_revision: &str,
        timepoint: u32,
        levels: Vec<u32>,
        layers: &[LayerChannelSummary],
    ) -> Self {
        Self {
            origin: origin.to_owned(),
            dataset: dataset.to_owned(),
            source_revision: source_revision.to_owned(),
            timepoint,
            levels,
            layers: layers
                .iter()
                .filter(|layer| layer.visible)
                .map(|layer| {
                    let placement = layer.canonical_placement();
                    SourcePlanLayerKey {
                        layer_id: layer.layer_id,
                        instance_id: layer.instance_id.clone(),
                        dataset_id: layer.dataset_id.clone(),
                        source_revision: layer.source_revision.clone(),
                        rotation_xyzw: placement.rotation_xyzw.map(f64::to_bits),
                        translation_xyz: placement.translation_xyz.map(f64::to_bits),
                        channels: layer
                            .channels
                            .iter()
                            .map(|channel| channel.source_index)
                            .collect(),
                    }
                })
                .collect(),
        }
    }
}

struct RawSourcePlanCache {
    resources: ResourceCache<SourcePlanKey, Arc<newvolim_residency::SourcePlan>>,
}

impl Default for RawSourcePlanCache {
    fn default() -> Self {
        Self {
            resources: ResourceCache::new(64, |_| 1),
        }
    }
}

impl RawSourcePlanCache {
    fn get(&mut self, key: &SourcePlanKey) -> Option<Arc<newvolim_residency::SourcePlan>> {
        self.resources.get_cloned(key)
    }

    fn insert(
        &mut self,
        key: SourcePlanKey,
        plan: newvolim_residency::SourcePlan,
    ) -> Arc<newvolim_residency::SourcePlan> {
        let plan = Arc::new(plan);
        self.resources.insert(key, plan.clone());
        plan
    }
}

struct RawLabelTileCache {
    resources: ResourceCache<String, Arc<newvolim_protocol::BinaryLabelTile>>,
}

struct LabelFetchClaim {
    cache: std::rc::Weak<RefCell<RawLabelTileCache>>,
    key: String,
}

impl Drop for LabelFetchClaim {
    fn drop(&mut self) {
        if let Some(cache) = self.cache.upgrade() {
            cache.borrow_mut().abandon_fetch(&self.key);
        }
    }
}

impl Default for RawLabelTileCache {
    fn default() -> Self {
        Self {
            resources: ResourceCache::new(LABEL_TILE_CACHE_BYTES, |tile| tile.ids.len() * 8),
        }
    }
}

impl RawLabelTileCache {
    fn get(&mut self, key: &str) -> Option<Arc<newvolim_protocol::BinaryLabelTile>> {
        self.resources.get_cloned(&key.to_owned())
    }

    fn insert(
        &mut self,
        key: String,
        tile: newvolim_protocol::BinaryLabelTile,
    ) -> Arc<newvolim_protocol::BinaryLabelTile> {
        let tile = Arc::new(tile);
        self.resources.insert(key, tile.clone());
        tile
    }

    fn claim_fetch(cache: &Rc<RefCell<Self>>, key: &str) -> Option<LabelFetchClaim> {
        cache
            .borrow_mut()
            .resources
            .claim_fetch(key.to_owned())
            .then(|| LabelFetchClaim {
                cache: Rc::downgrade(cache),
                key: key.to_owned(),
            })
    }

    fn abandon_fetch(&mut self, key: &str) {
        self.resources.release_fetch(&key.to_owned());
    }

    async fn wait_for_fetch(cache: &Rc<RefCell<Self>>, key: &str) -> bool {
        let receiver = cache.borrow_mut().resources.subscribe_fetch(key.to_owned());
        match receiver {
            Some(receiver) => receiver.await.unwrap_or(false),
            None => cache.borrow().resources.contains(&key.to_owned()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewMode {
    Grid,
    Xy,
    Xz,
    Yz,
    Volume,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AnalysisHistogramMode {
    #[default]
    Single,
    SplitSeparate,
    SplitOverlap,
}

impl AnalysisHistogramMode {
    fn from_id(id: &str) -> Self {
        match id {
            "split-separate" => Self::SplitSeparate,
            "split-overlap" => Self::SplitOverlap,
            _ => Self::Single,
        }
    }

    const fn is_split(self) -> bool {
        !matches!(self, Self::Single)
    }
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
    LandmarkPlace,
    LandmarkSelect,
    LandmarkRelocate,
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
            Self::LandmarkPlace => "Place landmark",
            Self::LandmarkSelect => "Select landmark",
            Self::LandmarkRelocate => "Relocate selected landmark",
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
        AnnotationTool::LandmarkPlace => view! { <span class="tool-glyph">"✦+"</span> }.into_any(),
        AnnotationTool::LandmarkSelect => view! { <span class="tool-glyph">"✦"</span> }.into_any(),
        AnnotationTool::LandmarkRelocate => view! { <span class="tool-glyph">"✦→"</span> }.into_any(),
    }
}

mod camera;
pub use camera::Camera;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(tag = "view", rename_all = "camelCase", deny_unknown_fields)]
enum ClipboardViewPosition {
    #[serde(rename = "2d")]
    TwoD {
        plane: Plane,
        focus: [f64; 3],
        zoom: f64,
        timepoint: u32,
    },
    #[serde(rename = "3d")]
    ThreeD {
        focus: [f64; 3],
        zoom: f32,
        orientation: [f32; 4],
        roll_degrees: f32,
        timepoint: u32,
    },
}

fn js_message(value: JsValue) -> String {
    value.as_string().unwrap_or_else(|| format!("{value:?}"))
}

async fn write_browser_clipboard(text: &str) -> Result<(), String> {
    let window = web_sys::window().ok_or_else(|| "browser window is unavailable".to_owned())?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
        .map_err(js_message)?;
    let clipboard =
        js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")).map_err(js_message)?;
    if clipboard.is_null() || clipboard.is_undefined() {
        return Err("browser clipboard is unavailable".into());
    }
    let method = js_sys::Reflect::get(&clipboard, &JsValue::from_str("writeText"))
        .map_err(js_message)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "browser clipboard cannot write text".to_owned())?;
    let promise = method
        .call1(&clipboard, &JsValue::from_str(text))
        .map_err(js_message)?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "browser clipboard write did not return a promise".to_owned())?;
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(js_message)?;
    Ok(())
}

/// Compatibility path for plain-HTTP deployments where the modern Clipboard API is deliberately
/// unavailable. The temporary textarea is selected only for the duration of `execCommand`; the
/// user never has to select or copy the JSON manually.
fn write_legacy_browser_clipboard(text: &str) -> Result<(), String> {
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| "browser document is unavailable".to_owned())?;
    let textarea = document
        .create_element("textarea")
        .map_err(js_message)?
        .dyn_into::<web_sys::HtmlTextAreaElement>()
        .map_err(|_| "could not create clipboard field".to_owned())?;
    textarea.set_value(text);
    textarea.set_attribute("readonly", "").map_err(js_message)?;
    textarea
        .set_attribute(
            "style",
            "position:fixed;left:-10000px;top:0;width:1px;height:1px;opacity:0",
        )
        .map_err(js_message)?;
    let body = document
        .body()
        .ok_or_else(|| "browser document has no body".to_owned())?;
    body.append_child(&textarea).map_err(js_message)?;
    textarea.select();
    let copied = document
        .dyn_into::<web_sys::HtmlDocument>()
        .map_err(|_| "browser does not expose clipboard compatibility support".to_owned())?
        .exec_command("copy")
        .map_err(js_message);
    textarea.remove();
    match copied {
        Ok(true) => Ok(()),
        Ok(false) => Err("browser refused clipboard access".into()),
        Err(message) => Err(message),
    }
}

async fn read_browser_clipboard() -> Result<String, String> {
    let window = web_sys::window().ok_or_else(|| "browser window is unavailable".to_owned())?;
    let navigator = js_sys::Reflect::get(window.as_ref(), &JsValue::from_str("navigator"))
        .map_err(js_message)?;
    let clipboard =
        js_sys::Reflect::get(&navigator, &JsValue::from_str("clipboard")).map_err(js_message)?;
    if clipboard.is_null() || clipboard.is_undefined() {
        return Err("browser clipboard is unavailable".into());
    }
    let method = js_sys::Reflect::get(&clipboard, &JsValue::from_str("readText"))
        .map_err(js_message)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "browser clipboard cannot read text".to_owned())?;
    let promise = method
        .call0(&clipboard)
        .map_err(js_message)?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "browser clipboard read did not return a promise".to_owned())?;
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .map_err(js_message)?
        .as_string()
        .ok_or_else(|| "browser clipboard did not contain text".to_owned())
}

async fn read_view_position_text() -> Result<Option<String>, String> {
    match read_browser_clipboard().await {
        Ok(text) => Ok(Some(text)),
        Err(_) => web_sys::window()
            .ok_or_else(|| "browser window is unavailable".to_owned())?
            .prompt_with_message("Paste one-line ROZT view JSON")
            .map_err(js_message),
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

/// Rotate a physical XYZ vector by the camera's XYZW orientation.
fn rotate_xyz(quaternion: [f32; 4], vector: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = quaternion;
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let first = cross([x, y, z], vector);
    let second = cross([x, y, z], first);
    std::array::from_fn(|axis| vector[axis] + 2.0 * (w * first[axis] + second[axis]))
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

mod label_ui_state;
pub use label_ui_state::LabelUiState;

/// The two clicks of the segment merge tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePick {
    /// Waiting for the first segment.
    First,
    /// The first segment was picked; the next click names the one to merge it with.
    Second(u64),
}

mod object_ui_state;
pub use object_ui_state::ObjectUiState;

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

mod measurement_ui_state;
pub use measurement_ui_state::MeasurementUiState;

/// Display choices for a label layer in the reduced Analysis image viewer. These are kept in a
/// name-keyed map, separate from dataset metadata, so moving to another image carries the choices
/// only to a label with the same semantic name.
#[derive(Clone, Copy, Debug, PartialEq)]
struct AnalysisLabelPreference {
    visible: bool,
    opacity: f64,
    outline: bool,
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
        .measurements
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
        .features
        .segmentations
        .get()
        .into_iter()
        .find(|result| result.label.as_deref() == Some(&layer.summary.name))
        .and_then(|result| result.objects);
    session
        .measurements
        .object_layers
        .get()
        .into_iter()
        .find(|objects| Some(&objects.summary.name) == paired_objects.as_ref())
        .and_then(|objects| {
            objects.review.map(|review| {
                let current_gate = session
                    .measurements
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

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DatasetResourceKey {
    dataset_id: String,
    source_revision: String,
}

#[derive(Clone)]
struct DatasetResource {
    descriptor: DatasetImageDescriptor,
    last_used: u64,
}

mod dataset_resource_pool;
use dataset_resource_pool::DatasetResourcePool;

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
    queued_binary: Vec<Vec<u8>>,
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

/// The last encoded server frame for a tab. The canvas DOM node is destroyed when the viewer is
/// replaced by Jobs, Analysis, Plates, or another dataset, so pixels cannot be cached by merely
/// retaining presentation state. Keeping the already-compressed frame makes remount repaint
/// immediate while a fresh request validates the current scene.
#[derive(Clone)]
struct CachedVolumeFrame {
    color: Arc<[u8]>,
    codec: newvolim_protocol::FrameCodec,
    width: u32,
    height: u32,
    presentation_key: String,
    markers: Option<(u64, u64)>,
}

enum VolumeFramePresentation {
    Drawn { decode_ms: f64, draw_ms: f64 },
    Superseded,
    CanvasPending,
}

/// The expensive, dataset-specific part of an inactive workspace tab. Durable bookmarks and
/// tab switching deliberately share [`ViewerSnapshot`] for semantic state; this private cache
/// also retains already rendered pixels and decoded browser chunks for an immediate repaint.
struct DatasetWorkspaceCache {
    viewer: ViewerSnapshot,
    renderer: Renderer,
    voxel_shape: Option<[u32; 3]>,
    voxel_spacing: [f64; 3],
    spatial_units: [Option<String>; 3],
    pyramid_shapes_xyz: Vec<[u32; 3]>,
    layers: Vec<LayerChannelSummary>,
    annotation_layers: Vec<AnnotationLayer>,
    annotation_instance: String,
    annotation_editors: annotation_editors::EditorWorkspace,
    annotation_visibility: HashMap<String, bool>,
    peer_annotations: Vec<instance_annotations::AnnotationDatasetSource>,
    annotation_layer: Option<u64>,
    annotation_styles: HashMap<u64, AnnotationViewStyle>,
    annotation_tool: AnnotationTool,
    label_layers: Vec<LabelUiState>,
    object_layers: Vec<ObjectUiState>,
    measurement_tables: Vec<MeasurementUiState>,
    segmentations: Vec<SegmentationSummary>,
    tracking: Vec<TrackingSummary>,
    volume_focus: [f64; 3],
    volume_center_locked: bool,
    volume_frame: Option<CachedVolumeFrame>,
    chunk_cache: Option<newvolim_residency::ChunkCache>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct WorkspaceRequestIdentity {
    origin: String,
    token: WorkspaceToken,
    route_name: String,
    workspace: DatasetWorkspaceIdentity,
}

#[derive(Clone, Debug)]
struct VolumeRequestStart {
    request_id: u64,
    lifecycle_token: RequestToken,
    presentation_key: String,
    /// Timestamp of the most recent input which selected this camera, before RAF coalescing.
    input_started_ms: f64,
    started_ms: f64,
    interactive: bool,
    scale: f64,
    profile_key: String,
}

#[derive(Clone, Copy, Debug)]
struct VolumeInteractionTelemetry {
    wall_ms: f64,
    server_ms: f64,
    delivery_ms: f64,
    scale: f64,
}

#[derive(Clone, Copy, Debug)]
struct VolumeInteractionProfile {
    scale: f64,
    telemetry: Option<VolumeInteractionTelemetry>,
    /// End-to-end cost of the most recent full-quality convergence. Expensive scenes need a
    /// longer quiet period before starting this work, otherwise short pauses while dragging
    /// repeatedly launch refinements that the next pointer event immediately supersedes.
    settled_ms: Option<f64>,
}

/// Interactive replies are a monotonic animation stream, even when a newer camera was queued
/// while one Palace pass was already running. Settled refinement checkpoints are deliberately
/// hidden after the first image; the final image must always replace that preview.
fn should_present_server_volume_frame(
    progress: newvolim_protocol::FrameProgress,
    first_frame_for_key: bool,
) -> bool {
    matches!(
        progress,
        newvolim_protocol::FrameProgress::Preview | newvolim_protocol::FrameProgress::Final
    ) || first_frame_for_key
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
    /// Active-tab scientific state is owned by domain stores. Components address these owners
    /// directly; the composition root does not mirror their projections as compatibility fields.
    workspace: DatasetWorkspace,
    annotations: AnnotationDomainStore,
    render: RenderStore,
    analysis: AnalysisDomainStore,
    segmentation: SegmentationDomainStore,
    measurements: MeasurementDomainStore,
    features: FeatureDomainStore,
    placement: PlacementDomainStore,
    presentation: PresentationDomainStore,
    pub origin: RwSignal<String>,
    pub origin_entry: RwSignal<String>,
    pub datasets: RwSignal<Vec<String>>,
    /// Authoritative catalog ownership and tree expansion state. DOM components consume pure
    /// projections rather than independently rebuilding directory and overlay relationships.
    pub catalog: RwSignal<CatalogStore>,
    /// Catalog-page state survives route changes and consumes the same authoritative catalog.
    catalog_view: CatalogViewStore,
    pub dataset: RwSignal<Option<String>>,
    pub open_datasets: RwSignal<Vec<String>>,
    /// Owns both inactive tab resources and the tokened open/metadata/restore lifecycle.
    tab_workspaces: StoredValue<TabWorkspaceStore<DatasetWorkspaceCache, ViewerSnapshot>>,
    route: RouteStore,
    pub auth_session: RwSignal<Option<AuthSession>>,
    pub auth_checked: RwSignal<bool>,
    /// Identifies the currently authoritative connect attempt, including A -> B -> A races.
    connection_generation: StoredValue<u64>,
    job_store: JobStore,
    /// A dataset may publish a bookmark named `Default view` as its canonical multi-image
    /// presentation. Apply it only on a genuinely fresh open; cached tabs and explicit shared
    /// links always take precedence.
    image_resources: StoredValue<DatasetResourcePool>,
    next_pane_id: StoredValue<u8>,
    pending_image_view: StoredValue<Option<PendingImageView>>,

    /// Plate workspace state and request identity share one lifecycle owner.
    plate: PlateDomainStore,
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
    /// The 3D camera target when it has been panned independently of the slice crosshair.
    pub volume_focus: RwSignal<[f64; 3]>,
    /// Follow the linked slice focus in 3D. A manual 3D pan turns this off.
    pub volume_center_locked: RwSignal<bool>,
    /// Whether image intensity volumes participate in 3D rendering. Overlays remain visible.
    pub image_volume_visible: RwSignal<bool>,
    pub lossy_interactive_volume: RwSignal<bool>,
    pub renderer: RwSignal<Renderer>,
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
    /// Scene-wide see-through depth (the server's `depthScale`), shown at once and sent
    /// latest-only.
    pub depth_scale: RwSignal<f32>,
    pub time_selection_policy: RwSignal<TimeSelectionPolicy>,
}

mod session_render;

mod session_annotations;

mod session_measurements;

mod session_sam_areas;

mod session_bookmarks_movies;

mod session_scene;

mod session_sam_preview;

mod session_jobs;

mod session_plate;

mod session_analysis;

mod session_lifecycle;

impl Session {
    fn accepts_connection(self, generation: u64, origin: &str) -> bool {
        self.connection_generation.get_value() == generation
            && self.origin.get_untracked() == origin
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
        let previous_origin = self.origin.get_untracked();
        let authority_changed = !previous_origin.is_empty() && previous_origin != origin;
        if authority_changed {
            if !self.close_inner(false) {
                return;
            }
            self.tab_workspaces.update_value(TabWorkspaceStore::clear);
            self.image_resources
                .set_value(DatasetResourcePool::default());
            self.pending_image_view.set_value(None);
            self.open_datasets.set(Vec::new());
            self.render.reset_authority();
            self.auth_session.set(None);
            self.segmentation.models.set(Vec::new());
            self.segmentation.model_revision_id.set(None);
        }
        self.job_store.reset_authority(authority_changed);
        let connection_generation = self
            .connection_generation
            .get_value()
            .wrapping_add(1)
            .max(1);
        self.connection_generation.set_value(connection_generation);
        self.origin.set(origin.clone());
        self.error.set(None);
        self.auth_checked.set(false);
        self.status.set(format!("Connecting to {origin}…"));
        spawn_local(async move {
            let auth = match get_json::<AuthSession>(&auth_session_url(&origin)).await {
                Ok(auth) if self.accepts_connection(connection_generation, &origin) => auth,
                Ok(_) => return,
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    self.auth_checked.set(true);
                    return self.fail(message);
                }
                Err(_) => return,
            };
            self.auth_session.set(Some(auth.clone()));
            self.auth_checked.set(true);
            if auth.required && !auth.authenticated {
                self.status.set("Login required".into());
                return;
            }
            self.open_jobs_socket();
            match get_json::<Vec<SegmentationModelRevision>>(&models_url(&origin)).await {
                Ok(models) if self.accepts_connection(connection_generation, &origin) => {
                    let selected = self.segmentation.model_revision_id.get_untracked();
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
                        self.segmentation.model_revision_id.set(default);
                    }
                    self.segmentation.models.set(models);
                }
                Ok(_) => return,
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    self.segmentation.models.set(Vec::new());
                    self.segmentation.model_revision_id.set(None);
                    self.fail(message);
                    return;
                }
                Err(_) => return,
            }
            self.status.set(format!("Listing datasets at {origin}…"));
            match get_json::<DatasetList>(&datasets_url(&origin)).await {
                Ok(list) if self.accepts_connection(connection_generation, &origin) => {
                    self.status
                        .set(format!("{} datasets at {origin}", list.entries.len()));
                    let wanted_route =
                        WorkspaceRoute::parse(&window().location().search().unwrap_or_default());
                    self.route.restore(wanted_route.clone());
                    self.apply_dataset_list(list);
                    if let Some(token) = wanted_route.shared_view.clone() {
                        self.status.set("Opening shared view…".into());
                        match get_json::<SharedView>(&shared_view_url(&origin, &token)).await {
                            Ok(shared)
                                if self.accepts_connection(connection_generation, &origin)
                                    && self
                                        .datasets
                                        .get_untracked()
                                        .contains(&shared.dataset_id) =>
                            {
                                let dataset = shared.dataset_id.clone();
                                self.presentation
                                    .pending_shared_view
                                    .set_value(Some(shared));
                                self.open(dataset);
                            }
                            Ok(_) if self.accepts_connection(connection_generation, &origin) => {
                                self.fail(
                                    "The shared view's dataset is not configured on this server",
                                )
                            }
                            Ok(_) => return,
                            Err(message)
                                if self.accepts_connection(connection_generation, &origin) =>
                            {
                                self.fail(message)
                            }
                            Err(_) => return,
                        }
                    } else {
                        let valid_route = if wanted_route.page == WorkspacePage::Dataset
                            && !wanted_route
                                .dataset
                                .as_ref()
                                .is_some_and(|name| self.datasets.get_untracked().contains(name))
                        {
                            WorkspaceRoute::default()
                        } else {
                            wanted_route
                        };
                        self.restore_workspace_route(valid_route);
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_connection(connection_generation, &origin) => {
                    self.fail(message)
                }
                Err(_) => {}
            }
        });
    }

    pub fn rescan_datasets(self, full: bool) {
        let origin = self.origin.get_untracked();
        self.status.set(if full {
            "Starting full catalog audit…".into()
        } else {
            "Starting incremental catalog scan…".into()
        });
        spawn_local(async move {
            match post_json::<CatalogScanStatus, _>(&datasets_rescan_url(&origin, full), &()).await
            {
                Ok(mut scan) => {
                    while scan.running {
                        self.status.set(format!("Catalog: {}…", scan.phase));
                        gloo_timers::future::TimeoutFuture::new(250).await;
                        match get_json::<CatalogScanStatus>(&datasets_rescan_url(&origin, false))
                            .await
                        {
                            Ok(next) => scan = next,
                            Err(message) => return self.fail(message),
                        }
                    }
                    if let Some(message) = scan.error {
                        return self.fail(message);
                    }
                    match get_json::<DatasetList>(&datasets_url(&origin)).await {
                        Ok(list) => {
                            let count = list.entries.len();
                            self.apply_dataset_list(list);
                            self.status.set(format!(
                                "Found {count} datasets in {:.2} s · {} metadata reused · {} read",
                                scan.elapsed_ms.unwrap_or(0) as f64 / 1000.0,
                                scan.metadata_reused,
                                scan.metadata_loaded,
                            ));
                        }
                        Err(message) => self.fail(message),
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub fn open(self, name: String) {
        if self.dataset.get_untracked().as_ref() == Some(&name) {
            let remount = self.route.page.get_untracked() != WorkspacePage::Dataset;
            self.route.page.set(WorkspacePage::Dataset);
            update_workspace_url(WorkspacePage::Dataset, Some(&name), None);
            if remount {
                // `<Show>` replaces the complete viewer subtree on workspace-page changes. Its
                // new canvas has no pixels even though semantic presentation state survived.
                self.render.volume_presented_key.set(None);
                request_animation_frame(move || {
                    self.repaint_cached_volume_frame();
                    self.request_orthogonal();
                    self.request_volume();
                });
            }
            return;
        }
        let Some(record) = self
            .catalog
            .with_untracked(|catalog| catalog.record_for_route(&name).cloned())
        else {
            self.fail(format!(
                "Cannot open {name}: its canonical catalog identity is not available"
            ));
            return;
        };
        if !self.close_preserving_tab() {
            return;
        }
        self.open_datasets.update(|datasets| {
            if !datasets.contains(&name) {
                datasets.push(name.clone());
            }
        });
        save_open_datasets(&self.open_datasets.get_untracked());
        self.route.page.set(WorkspacePage::Dataset);
        self.dataset.set(Some(name.clone()));
        self.workspace
            .activate(record.id, record.publication_version, record.fingerprint);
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
        self.presentation
            .pending_default_view
            .set_value(!had_cached && self.presentation.pending_shared_view.get_value().is_none());
        self.tab_workspaces.update_value(|tabs| {
            tabs.begin_open(name.clone(), cached.clone());
        });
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
            if had_cached {
                self.repaint_cached_volume_frame();
                self.request_volume();
            }
        });
    }

    pub fn close(self) -> bool {
        self.close_inner(false)
    }

    pub fn close_tab(self, name: String) {
        let active = self.dataset.get_untracked().as_ref() == Some(&name);
        if active && !self.close() {
            return;
        }
        self.open_datasets
            .update(|datasets| datasets.retain(|dataset| dataset != &name));
        save_open_datasets(&self.open_datasets.get_untracked());
        self.tab_workspaces
            .update_value(|tabs| tabs.remove_cached(&name));
        if active {
            if let Some(next) = self.open_datasets.get_untracked().last().cloned() {
                self.open(next);
            } else {
                self.route.page.set(WorkspacePage::Datasets);
                update_workspace_url(WorkspacePage::Datasets, None, None);
            }
        }
    }

    /// Submit `dataset.build-pyramid` for `dataset` and follow it from the viewer.
    pub fn build_pyramid_job(self, dataset: String) {
        let origin = self.origin.get_untracked();
        let request = JobSubmission::typed::<BuildPyramidJob>(
            dataset.clone(),
            &newvolim_protocol::BuildPyramidJobPayload::default(),
            JobOutputTarget::default(),
        )
        .expect("the built-in pyramid payload is serializable");
        self.job_store.pyramid.set(Some(PyramidJobView {
            id: String::new(),
            dataset: dataset.clone(),
            state: JobLifecycleState::Accepted,
            percent: None,
            message: "Submitting…".into(),
        }));
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(summary) => {
                    self.job_store.pyramid.set(Some(PyramidJobView {
                        id: summary.id,
                        dataset,
                        state: summary.state,
                        percent: None,
                        message: summary.progress.message,
                    }));
                    self.refresh_jobs();
                }
                Err(message) => {
                    self.job_store.pyramid.set(None);
                    self.fail(message);
                }
            }
        });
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

    /// The see-through depth: shown at once, sent latest-only, then the volume follows.
    pub fn set_depth_scale(self, scale: f32) {
        self.depth_scale.set(scale);
        self.queue_settings();
    }

    pub fn set_timepoint(self, timepoint: u32) {
        let timepoint = timepoint.min(
            self.workspace
                .timepoint_count
                .get_untracked()
                .saturating_sub(1),
        );
        if timepoint == self.workspace.timepoint.get_untracked() {
            return;
        }
        self.workspace
            .dispatch(DatasetCommand::SetTimepoint(timepoint));
        self.tile_generation
            .update(|generation| *generation = generation.wrapping_add(1));
        // Decoded chunks are immutable and keyed by source revision + timepoint. Retaining them
        // is safe and makes returning to a timepoint or another tab immediate.
        self.close_line_profile();
        self.measurements
            .profile_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.queue_settings();
        self.reload_timed_objects();
        self.on_tracking_timepoint();
    }

    pub fn set_time_selection_policy(self, policy: TimeSelectionPolicy) {
        if policy == self.time_selection_policy.get_untracked() {
            return;
        }
        self.time_selection_policy.set(policy);
        self.queue_settings();
    }

    /// Plane canvases react directly to navigation and fetch raw source chunks. Kept as a narrow
    /// invalidation hook while callers are migrated away from the old socket-frame vocabulary.
    pub fn request_orthogonal(self) {
        self.render.ortho_dirty.set_value(false);
        self.tile_generation
            .update(|generation| *generation = generation.wrapping_add(1));
    }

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
                self.workspace
                    .layers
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
        let interactive = self.render.volume_preview.get_value();
        let in_flight_interactive = self
            .render
            .volume_request_start
            .get_value()
            .filter(|request| self.active_volume_request_id() == Some(request.request_id))
            .is_some_and(|request| request.interactive);
        if self.active_volume_request_id().is_some()
            && !self.volume_lifecycle_refining()
            && !interactive
            && !in_flight_interactive
        {
            self.render.volume_dirty.set_value(true);
            return;
        }
        let profile_key = self.volume_interaction_profile_key();
        let profile = self
            .render
            .volume_interaction_profiles
            .get_value()
            .get(&profile_key)
            .copied()
            .unwrap_or(VolumeInteractionProfile {
                scale: INTERACTION_SCALE_RANGE.0,
                telemetry: None,
                settled_ms: None,
            });
        let interactive_scale = if interactive {
            nearest_interaction_scale_bucket(profile.scale)
        } else {
            1.0
        };
        self.render
            .volume_interactive_scale
            .set_value(interactive_scale);
        self.render
            .volume_interaction_telemetry
            .set_value(profile.telemetry);
        let (width, height) = self
            .render
            .volume_pane
            .get_untracked()
            .map(|pane| {
                // A server image is displayed by CSS and gains no additional information from
                // device-pixel oversampling. On a 2× display the old policy rendered, encoded,
                // transferred and decoded four times as many pixels. Browser WebGPU still needs
                // the physical backing-store extent.
                let size = match self.renderer.get_untracked() {
                    Renderer::Server => css_display_size(&pane),
                    Renderer::Browser => physical_size(&pane),
                };
                let size = self
                    .presentation
                    .movie
                    .get_untracked()
                    .map_or(size, |movie| {
                        fit_size_to_aspect(
                            size,
                            movie.default_render.width,
                            movie.default_render.height,
                        )
                    });
                if interactive {
                    scaled_preview_size(size, interactive_scale)
                } else {
                    size
                }
            })
            .unwrap_or((256, 256));
        let camera = self.camera.get_untracked();
        let focus_xyz = self
            .workspace
            .voxel_shape
            .get_untracked()
            .map(|shape| normalized_focus_xyz(self.effective_volume_focus(), shape));
        let request_id = self.next_request_id();
        let presentation_key = self.frame_presentation_key();
        let preview_already_presented = self.render.volume_presented_key.get_untracked().as_deref()
            == Some(presentation_key.as_str());
        let started_ms = js_sys::Date::now();
        let input_started_ms = self
            .render
            .volume_input_started_ms
            .get_value()
            .unwrap_or(started_ms);
        if !interactive {
            self.render.volume_input_started_ms.set_value(None);
        }
        let lifecycle_token = self
            .render
            .volume_lifecycle
            .try_update_value(|lifecycle| lifecycle.request(presentation_key.clone(), "server"))
            .expect("volume lifecycle exists while the viewer is mounted");
        self.render
            .volume_request_start
            .set_value(Some(VolumeRequestStart {
                request_id,
                lifecycle_token,
                presentation_key: presentation_key.clone(),
                input_started_ms,
                started_ms,
                interactive,
                scale: if interactive { interactive_scale } else { 1.0 },
                profile_key,
            }));
        self.render.volume_dirty.set_value(false);
        self.update_busy();
        let mut movie_scene = self.frame_volume_scene();
        // Camera is carried by the fixed render message. Keeping it out of scene identity is what
        // makes pointer motion a 88-byte binary request instead of a repeated scene document.
        if let Some(scene) = &mut movie_scene {
            scene.camera.orientation = [0.0, 0.0, 0.0, 1.0];
            scene.camera.focus_xyz = [0.0; 3];
            scene.camera.zoom = 1.0;
        }
        let scene = VolumeScene {
            dataset,
            object_overlays: self.object_overlay_requests(),
            selected_label_overlays: self.selected_label_overlay_requests(),
            instance_overlays: self.instance_overlay_requests(),
            movie_scene,
        };
        let scene_revision = match self.render.volume_wire_scene.get_value() {
            Some((revision, installed)) if installed == scene => revision,
            _ => {
                let revision = self.render.next_volume_scene_revision.get_value().max(1);
                self.render
                    .next_volume_scene_revision
                    .set_value(revision.wrapping_add(1).max(1));
                let message = BinarySetVolumeScene {
                    scene_revision: revision,
                    scene: scene.clone(),
                };
                match message.encode() {
                    Ok(bytes) => self.socket_send_binary(bytes),
                    Err(error) => {
                        self.render.volume_lifecycle.update_value(|lifecycle| {
                            lifecycle.fail(lifecycle_token, &presentation_key, error.clone());
                        });
                        self.render.volume_request_start.set_value(None);
                        self.update_busy();
                        return self.fail(error);
                    }
                }
                self.render
                    .volume_wire_scene
                    .set_value(Some((revision, scene)));
                revision
            }
        };
        let render_intent = if interactive {
            newvolim_protocol::VolumeRenderIntent::Interactive
        } else if preview_already_presented {
            newvolim_protocol::VolumeRenderIntent::Final
        } else {
            newvolim_protocol::VolumeRenderIntent::Settled
        };
        let request = BinaryRenderVolume {
            request_id,
            view_generation: request_id,
            scene_revision,
            width,
            height,
            zoom: camera.zoom,
            focus_xyz,
            orientation: camera.orientation,
            render_intent,
            depth: false,
            lossy_interactive: interactive && self.lossy_interactive_volume.get_untracked(),
        };
        match request.encode() {
            Ok(bytes) => self.socket_send_binary(bytes),
            Err(error) => {
                self.render.volume_lifecycle.update_value(|lifecycle| {
                    lifecycle.fail(lifecycle_token, &presentation_key, error.clone());
                });
                self.render.volume_request_start.set_value(None);
                self.update_busy();
                self.fail(error);
            }
        }
    }

    /// Move the crosshair to a voxel (from the sliders or the orientation box): the focus goes
    /// to that voxel's centre.
    pub fn move_crosshair(self, next: [u32; 3]) {
        let Some(shape) = self.workspace.voxel_shape.get_untracked() else {
            return;
        };
        let clamped = VoxelIndex::clamped(next, shape);
        let next_focus = clamped.center().into_array();
        let clamped = clamped.into_array();
        let moved = self.workspace.focus.get_untracked() != next_focus;
        self.workspace
            .dispatch(DatasetCommand::SetFocus(next_focus));
        if clamped != self.workspace.crosshair.get_untracked() {
            self.workspace
                .dispatch(DatasetCommand::SetCrosshair(clamped));
            self.show_cached_sam_propagation_slice(clamped[2]);
            if !self.uses_plane_tile_cache() {
                self.request_orthogonal();
            }
        }
        if moved && self.view_mode.get_untracked().shows_volume() {
            self.request_interactive_volume();
        }
    }

    /// Move the focus continuously (a pan): the crosshair follows as its floor, and the slices
    /// are re-cut only when that integer changes.
    pub fn set_focus(self, next: [f64; 3]) {
        let Some(shape) = self.workspace.voxel_shape.get_untracked() else {
            return;
        };
        let clamped = VoxelFocus::clamped(next, shape);
        let crosshair = clamped.containing_voxel(shape).into_array();
        let clamped = clamped.into_array();
        let moved = self.workspace.focus.get_untracked() != clamped;
        self.workspace.focus.set(clamped);
        if crosshair != self.workspace.crosshair.get_untracked() {
            self.workspace.crosshair.set(crosshair);
            self.show_cached_sam_propagation_slice(crosshair[2]);
            if !self.uses_plane_tile_cache() {
                self.request_orthogonal();
            }
        }
        if moved && self.view_mode.get_untracked().shows_volume() {
            self.request_interactive_volume();
        }
    }

    pub fn set_volume_center_locked(self, locked: bool) {
        if locked == self.volume_center_locked.get_untracked() {
            return;
        }
        // Seed the independent target from the point that is currently on screen. Re-enabling
        // the lock deliberately snaps the volume back to the linked slice crosshair.
        self.volume_focus.set(self.effective_volume_focus());
        self.volume_center_locked.set(locked);
        self.request_interactive_volume();
    }

    /// Pan the volume target in the camera's screen plane. The target is stored in voxel XYZ,
    /// while the camera basis is physical XYZ, so anisotropic datasets are converted through
    /// their physical extents before the new target is clamped to the image.
    pub fn pan_volume_by(self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let Some(shape) = self.workspace.voxel_shape.get_untracked() else {
            return;
        };
        let (width, height) = self
            .render
            .volume_pane
            .get_untracked()
            .map(|pane| physical_size(&pane))
            .unwrap_or((256, 256));
        let short_side = width.min(height).max(1) as f64;
        let camera = self.camera.get_untracked();
        let right = rotate_xyz(camera.orientation, [1.0, 0.0, 0.0]);
        let up = rotate_xyz(camera.orientation, [0.0, 1.0, 0.0]);
        let spacing = self.workspace.voxel_spacing.get_untracked();
        let physical_extent: [f64; 3] =
            std::array::from_fn(|axis| f64::from(shape[axis].max(1)) * spacing[axis].max(1e-12));
        let longest_extent = physical_extent.iter().copied().fold(0.0_f64, f64::max);
        let world_per_pixel = f64::from(camera.zoom) * longest_extent / short_side;
        let current = self.effective_volume_focus();
        let next = std::array::from_fn(|axis| {
            // Both components use grab-and-drag semantics: moving the pointer right/down moves
            // the rendered volume right/down. Browser Y grows downward, whereas the camera's
            // local up vector grows toward the top of the pane.
            let physical_delta = (-f64::from(dx) * f64::from(right[axis])
                - f64::from(dy) * f64::from(up[axis]))
                * world_per_pixel;
            (current[axis] + physical_delta / spacing[axis].max(1e-12))
                .clamp(0.0, f64::from(shape[axis].max(1)))
        });
        if next == current {
            return;
        }
        self.volume_focus.set(next);
        self.volume_center_locked.set(false);
        self.request_interactive_volume();
    }

    pub fn orbit_by(self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        self.camera
            .update(|camera| camera.orientation = drag_orientation(camera.orientation, dx, dy));
        self.request_interactive_volume();
    }

    pub fn set_camera_roll(self, degrees: f32) {
        if !degrees.is_finite() {
            return;
        }
        let degrees = degrees.clamp(-180.0, 180.0);
        self.camera.update(|camera| {
            let delta = (degrees - camera.roll_degrees).to_radians();
            camera.orientation = roll_orientation(camera.orientation, delta);
            camera.roll_degrees = degrees;
        });
        self.request_interactive_volume();
    }

    pub fn zoom_by(self, factor: f32) {
        self.camera
            .update(|camera| camera.zoom = (camera.zoom * factor).max(MIN_VOLUME_ZOOM));
        self.request_interactive_volume();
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
        if self.measurements.gate_editor.get_untracked().is_none()
            && self.pane_preset.get_untracked() != PanePreset::TwoDProfile
        {
            if matches!(mode, ViewMode::Grid | ViewMode::Volume) {
                self.pane_preset.set(PanePreset::VolumeReview);
            } else if mode == ViewMode::Xy
                && self
                    .workspace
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

    /// One channel edit: shown at once, sent latest-only, then both frames follow.
    pub fn set_channel(self, layer_id: u64, channel: usize, state: ChannelStateInput) {
        self.workspace.layers.update(|layers| {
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
                    self.render.channel_tile_dirty.set_value(true);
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
        if self.render.channel_inflight.get_value() {
            self.render.channel_dirty.set_value(Some(edit));
            return;
        }
        self.post_channel(edit);
    }

    /// Show or hide one image layer. With every image layer hidden, 3D shows the detection
    /// markers and annotations on an empty frame and 2D shows overlays on the background.
    pub fn set_layer_visible(self, layer_id: u64, visible: bool) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        self.workspace.layers.update(|layers| {
            if let Some(layer) = layers.iter_mut().find(|layer| layer.layer_id == layer_id) {
                layer.visible = visible;
            }
        });
        let url =
            layer_visibility_url(&self.origin.get_untracked(), &identity.route_name, layer_id);
        spawn_local(async move {
            match put_json::<Vec<LayerChannelSummary>, _>(&url, &LayerVisibility { visible }).await
            {
                Ok(layers) => {
                    if self.accepts_workspace_request(&identity) {
                        self.workspace.layers.set(layers);
                        self.error.set(None);
                    }
                }
                Err(message) if self.accepts_workspace_request(&identity) => self.fail(message),
                Err(_) => return,
            }
            if !self.accepts_workspace_request(&identity) {
                return;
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
        self.workspace.layers.with(|layers| {
            layers
                .iter()
                .any(|layer| layer.visible && layer.channels.iter().any(|channel| channel.enabled))
        })
    }

    pub fn set_slice_window(self, layer_id: u64, channel: usize, window: [f64; 2]) {
        if !window.iter().all(|value| value.is_finite()) || window[0] >= window[1] {
            return;
        }
        self.workspace.slice_windows.update(|windows| {
            windows.insert((layer_id, channel), window);
        });
        self.tile_generation
            .update(|generation| *generation = generation.wrapping_add(1));
        self.queue_sam_work_area_save();
        // The same transfer function drives slices and volumes. Persist it through the normal
        // channel edit path so the server renderer and browser scene planner see the same LUT.
        let state = self.workspace.layers.with_untracked(|layers| {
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

    pub fn set_volume_channel_mode(
        self,
        layer_id: u64,
        channel: usize,
        mode: &str,
        default_isovalue: f32,
    ) {
        let key = (layer_id, channel);
        self.workspace.volume_channel_exclusions.update(|excluded| {
            if mode == "hidden" {
                excluded.insert(key);
            } else {
                excluded.remove(&key);
            }
        });
        self.workspace
            .volume_channel_isosurfaces
            .update(|isosurfaces| {
                if mode == "isosurface" {
                    isosurfaces.entry(key).or_insert(default_isovalue);
                } else {
                    isosurfaces.remove(&key);
                }
            });
        self.request_volume();
    }

    pub fn set_volume_channel_isovalue(self, layer_id: u64, channel: usize, value: f32) {
        if value.is_finite() {
            self.workspace
                .volume_channel_isosurfaces
                .update(|isosurfaces| {
                    isosurfaces.insert((layer_id, channel), value);
                });
            self.request_volume();
        }
    }

    pub fn add_layer(self, layer_dataset: String) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let url = layers_url(&self.origin.get_untracked(), &identity.route_name);
        let instance_id = format!(
            "image-{:.0}-{}",
            js_sys::Date::now(),
            self.workspace.layers.get_untracked().len()
        );
        self.status.set(format!("Adding layer {layer_dataset}…"));
        spawn_local(async move {
            match post_json::<Vec<LayerChannelSummary>, _>(
                &url,
                &ImageInstanceAddRequest {
                    dataset_id: layer_dataset,
                    instance_id,
                },
            )
            .await
            {
                Ok(layers) => {
                    if self.accepts_workspace_request(&identity) {
                        self.image_layers_changed(layers, "Layer added");
                    }
                }
                Err(message) if self.accepts_workspace_request(&identity) => self.fail(message),
                Err(_) => {}
            }
        });
    }

    pub fn remove_image_layer(self, layer_id: u64) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let url = layer_url(&self.origin.get_untracked(), &identity.route_name, layer_id);
        spawn_local(async move {
            match delete_json::<Vec<LayerChannelSummary>>(&url).await {
                Ok(layers) if self.accepts_workspace_request(&identity) => {
                    self.image_layers_changed(layers, "Image removed")
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => self.fail(message),
                Err(_) => {}
            }
        });
    }

    pub fn move_image_layer(self, layer_id: u64, direction: i8) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let url = layer_order_url(&self.origin.get_untracked(), &identity.route_name, layer_id);
        spawn_local(async move {
            match put_json::<Vec<LayerChannelSummary>, _>(
                &url,
                &ImageInstanceOrderEdit { direction },
            )
            .await
            {
                Ok(layers) if self.accepts_workspace_request(&identity) => {
                    self.image_layers_changed(layers, "Image order changed")
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => self.fail(message),
                Err(_) => {}
            }
        });
    }

    pub fn set_image_layer_translation(self, layer_id: u64, translation_xyz: [f64; 3]) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        if translation_xyz.iter().any(|value| !value.is_finite()) {
            self.fail("Image translation must contain three finite numbers");
            return;
        }
        let url = layer_transform_url(&self.origin.get_untracked(), &identity.route_name, layer_id);
        spawn_local(async move {
            match put_json::<Vec<LayerChannelSummary>, _>(
                &url,
                &ImageInstanceTransformEdit { translation_xyz },
            )
            .await
            {
                Ok(layers) if self.accepts_workspace_request(&identity) => {
                    self.image_layers_changed(layers, "Image placement changed")
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => self.fail(message),
                Err(_) => {}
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

/// Browser 3D joins the same in-flight fetches and decoded cache as every 2D pane.
async fn fetch_chunks(
    origin: &str,
    dataset: &str,
    client: &mut newvolim_residency::ClientResidency,
    missing: &[newvolim_residency::ChunkRequest],
    batch_generation: u64,
) -> Result<(), String> {
    fetch_chunk_requests(origin, dataset, client.cache(), missing, batch_generation).await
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
            primitive
                .and_then(|primitive| {
                    primitive.with_opacity(1.0 - (record[2] >> 24) as f32 / 255.0)
                })
                .ok_or_else(|| "annotation projection contains invalid coordinates".into())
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

fn view_get(url: &str) -> gloo_net::http::RequestBuilder {
    gloo_net::http::Request::get(url).header("x-rozt-view", &view_scope())
}

fn mutation_request(request: gloo_net::http::RequestBuilder) -> gloo_net::http::RequestBuilder {
    let request = request.header("x-rozt-view", &view_scope());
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
    let response = view_get(url)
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
    let response = view_get(url)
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

async fn upload_and_submit_conversion(
    origin: String,
    file: web_sys::File,
    output: JobOutputTarget,
    progress: RwSignal<String>,
    batch_index: usize,
    batch_total: usize,
) -> Result<JobSummary, String> {
    let request = UploadCreateRequest {
        files: vec![UploadFileSpec {
            name: file.name(),
            size: file.size() as u64,
        }],
    };
    let upload_url =
        api::route_url::<newvolim_protocol::endpoints::LegacyUploadsCreate, 0>(&origin, []);
    let upload = post_json::<UploadSessionSummary, _>(&upload_url, &request).await?;
    let total = (file.size() as u64).max(1);
    let mut sent = 0_u64;
    let mut offset = 0_u64;
    while offset < file.size() as u64 {
        let end = (offset + upload.chunk_size as u64).min(file.size() as u64);
        let chunk_len = end - offset;
        let blob = file
            .slice_with_f64_and_f64(offset as f64, end as f64)
            .map_err(js_error)?;
        let buffer = wasm_bindgen_futures::JsFuture::from(blob.array_buffer())
            .await
            .map_err(js_error)?;
        let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
        let url = format!(
            "{}?offset={offset}",
            api::route_url::<newvolim_protocol::endpoints::LegacyUploadsAppend, 2>(
                &origin,
                [("id", upload.id.clone()), ("index", "0".into())],
            )
        );
        let response = mutation_request(gloo_net::http::Request::put(&url))
            .body(bytes)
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
        offset = end;
        sent += chunk_len;
        let percent = (100.0 * sent as f64 / total as f64).min(100.0);
        progress.set(format!(
            "Image {batch_index}/{batch_total}: uploading {} · {percent:.1}%",
            file.name()
        ));
    }
    let complete_url = api::route_url::<newvolim_protocol::endpoints::LegacyUploadsComplete, 1>(
        &origin,
        [("id", upload.id.clone())],
    );
    let response = mutation_request(gloo_net::http::Request::post(&complete_url))
        .send()
        .await
        .map_err(|error| format!("POST {complete_url}: {error}"))?;
    if !response.ok() {
        return Err(format!(
            "POST {complete_url}: {} {}",
            response.status(),
            response.text().await.unwrap_or_default()
        ));
    }
    let input_file = file.name();
    progress.set(format!(
        "Image {batch_index}/{batch_total}: upload complete · submitting conversion…"
    ));
    let input_dataset = format!("upload:{}", upload.id);
    let payload = ConvertOmeZarrJobPayload {
        upload_id: upload.id,
        input_file,
        series: Vec::new(),
        chunk_zyx: [32, 64, 64],
        target_min_size: 256,
        compression: ConversionCompression::Zstd,
        compression_level: 3,
        downsampling: ConversionDownsampling::Average,
    };
    let request = JobSubmission::typed::<ConvertOmeZarrJob>(input_dataset, &payload, output)
        .map_err(|error| error.to_string())?;
    post_json(&jobs_url(&origin), &request).await
}

fn conversion_dataset_name(source_name: &str) -> String {
    let lower = source_name.to_ascii_lowercase();
    let suffix = [
        ".ome.tiff",
        ".ome.tif",
        ".tiff",
        ".tif",
        ".nd2",
        ".czi",
        ".lif",
        ".ims",
        ".lsm",
    ]
    .into_iter()
    .find(|suffix| lower.ends_with(suffix));
    let stem = suffix
        .map(|suffix| &source_name[..source_name.len() - suffix.len()])
        .unwrap_or_else(|| {
            source_name
                .rsplit_once('.')
                .map_or(source_name, |(stem, _)| stem)
        });
    let safe = stem
        .trim()
        .chars()
        .map(|character| match character {
            '/' | '\\' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect::<String>();
    format!("{}.ome.zarr", if safe.is_empty() { "image" } else { &safe })
}

fn conversion_output_path(directory: &str, source_name: &str) -> String {
    let directory = directory.trim().trim_end_matches('/');
    let name = conversion_dataset_name(source_name);
    if directory.is_empty() {
        name
    } else {
        format!("{directory}/{name}")
    }
}

fn valid_output_directory(directory: &str) -> bool {
    let directory = directory.trim();
    let normalized = directory.trim_end_matches('/');
    directory.is_empty()
        || (!directory.starts_with('/')
            && !directory.contains('\\')
            && normalized
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != ".."))
}

fn unique_conversion_output_paths(names: &[String], directory: &str) -> bool {
    let mut paths = HashSet::new();
    names
        .iter()
        .all(|name| paths.insert(conversion_output_path(directory, name)))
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
                    statistic: track.stat.to_string(),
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
                        stat: serde_json::from_value(serde_json::Value::String(statistic))
                            .unwrap_or(TrackStat::Mean),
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
    let route = WorkspaceRoute {
        page,
        dataset: (page == WorkspacePage::Dataset)
            .then(|| dataset.map(str::to_owned))
            .flatten(),
        job: job.map(str::to_owned),
        plate: (page == WorkspacePage::Plates)
            .then(|| dataset.map(str::to_owned))
            .flatten(),
        collection: (page == WorkspacePage::Analysis)
            .then(|| dataset.map(str::to_owned))
            .flatten(),
        ..WorkspaceRoute::default()
    };
    let query = route.query();
    let url = if query.is_empty() {
        pathname
    } else {
        format!("{pathname}?{query}")
    };
    let current = format!(
        "{}{}",
        location.pathname().unwrap_or_default(),
        location.search().unwrap_or_default()
    );
    if current == url {
        return;
    }
    if let Ok(history) = window().history() {
        let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&url));
    }
}

fn open_jobs_launch_url(launch_id: &str) {
    let location = window().location();
    let Ok(pathname) = location.pathname() else {
        return;
    };
    let query = WorkspaceRoute {
        page: WorkspacePage::Jobs,
        launch: Some(launch_id.to_owned()),
        ..WorkspaceRoute::default()
    }
    .query();
    let url = format!("{pathname}?{query}");
    if let Ok(history) = window().history() {
        let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&url));
    }
}

/// A pane's size in physical pixels: the renderer's targets are sized in device pixels.
fn physical_size(element: &web_sys::Element) -> (u32, u32) {
    let scale = window().device_pixel_ratio().max(0.5);
    let size = |css: i32| ((css.max(1) as f64 * scale).floor() as u32).clamp(1, MAX_FRAME_SIDE);
    (size(element.client_width()), size(element.client_height()))
}

/// Pixel extent for a server image painted into an HTML pane. CSS stretches the returned image
/// over exactly this box, so multiplying by device pixel ratio only increases server and wire
/// work; it does not change layout or picking coordinates.
fn css_display_size(element: &web_sys::Element) -> (u32, u32) {
    let size = |css: i32| {
        u32::try_from(css.max(1))
            .unwrap_or(1)
            .clamp(1, MAX_FRAME_SIDE)
    };
    (size(element.client_width()), size(element.client_height()))
}

fn scaled_preview_size(size: (u32, u32), scale: f64) -> (u32, u32) {
    let scale = scale.clamp(INTERACTION_SCALE_RANGE.0, INTERACTION_SCALE_RANGE.1);
    (
        (f64::from(size.0) * scale).ceil().max(1.0) as u32,
        (f64::from(size.1) * scale).ceil().max(1.0) as u32,
    )
}

fn nearest_interaction_scale_bucket(scale: f64) -> f64 {
    INTERACTION_SCALE_BUCKETS
        .into_iter()
        .min_by(|left, right| (scale - left).abs().total_cmp(&(scale - right).abs()))
        .unwrap_or(INTERACTION_SCALE_BUCKETS[0])
}

fn interaction_settle_delay_ms(last_settled_ms: Option<f64>) -> u32 {
    // About one third of the last convergence prevents a costly final request during a natural
    // hand pause without making the sharp frame feel detached from interaction.
    last_settled_ms
        .filter(|milliseconds| milliseconds.is_finite() && *milliseconds >= 0.0)
        .map(|milliseconds| (110.0 + milliseconds * 0.35).clamp(110.0, 450.0) as u32)
        .unwrap_or(INTERACTION_SETTLE_MS)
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

fn keyboard_event_edits_field(ev: &web_sys::KeyboardEvent) -> bool {
    let Some(element) = ev
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    else {
        return false;
    };
    if matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
        return true;
    }
    element
        .closest("[contenteditable]:not([contenteditable=\"false\"])")
        .ok()
        .flatten()
        .is_some()
}

// ---- components ---------------------------------------------------------------------------

#[component]
pub fn App() -> impl IntoView {
    let session = Session::new();
    provide_context(session);
    session.connect();
    Effect::new(move |_| {
        let page = session.route.page.get();
        session.route.current.set(WorkspaceRoute {
            page,
            dataset: (page == WorkspacePage::Dataset)
                .then(|| session.dataset.get())
                .flatten(),
            job: (page == WorkspacePage::Jobs)
                .then(|| {
                    session
                        .job_store
                        .selected
                        .get()
                        .map(|detail| detail.summary.id)
                })
                .flatten(),
            plate: (page == WorkspacePage::Plates)
                .then(|| session.plate.selected.get().map(|plate| plate.id))
                .flatten(),
            collection: (page == WorkspacePage::Analysis)
                .then(|| {
                    session
                        .analysis
                        .selected_collection
                        .get()
                        .map(|collection| collection.id.0)
                })
                .flatten(),
            ..WorkspaceRoute::default()
        });
    });
    window_event_listener(leptos::ev::popstate, move |_| {
        let route = WorkspaceRoute::parse(&window().location().search().unwrap_or_default());
        session.restore_workspace_route(route);
    });
    Effect::new(move |_| {
        let _ = session.workspace.layers.get();
        let _ = session.placement.overlay_states.get();
        let _ = session.workspace.timepoint.get();
        session.refresh_instance_overlays();
    });
    Effect::new(move |_| {
        let _ = session.measurements.feature_generation.get();
        if session.dataset.get_untracked().is_some()
            && session
                .measurements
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
        if session.annotations.tool.get() != AnnotationTool::Select
            && session
                .measurements
                .proofread
                .with_untracked(|s| s.tool.is_some())
        {
            session.set_proof_tool(None);
        }
    });
    window_event_listener(leptos::ev::keydown, move |ev| {
        if keyboard_event_edits_field(&ev) {
            return;
        }
        if session.route.page.get_untracked() == WorkspacePage::Dataset
            && session.dataset.get_untracked().is_some()
            && !(ev.ctrl_key() || ev.meta_key() || ev.alt_key())
            && matches!(
                ev.key().to_ascii_lowercase().as_str(),
                "a" | "d" | "w" | "s"
            )
        {
            ev.prevent_default();
            match ev.key().to_ascii_lowercase().as_str() {
                "a" => session.set_timepoint(
                    session
                        .workspace
                        .timepoint
                        .get_untracked()
                        .saturating_sub(1),
                ),
                "d" => session.set_timepoint(
                    session
                        .workspace
                        .timepoint
                        .get_untracked()
                        .saturating_add(1)
                        .min(
                            session
                                .workspace
                                .timepoint_count
                                .get_untracked()
                                .saturating_sub(1),
                        ),
                ),
                "w" => {
                    let mut next = session.workspace.crosshair.get_untracked();
                    next[2] = next[2].saturating_add(1);
                    session.move_crosshair(next);
                }
                "s" => {
                    let mut next = session.workspace.crosshair.get_untracked();
                    next[2] = next[2].saturating_sub(1);
                    session.move_crosshair(next);
                }
                _ => unreachable!(),
            }
            return;
        }
        if session.route.page.get_untracked() != WorkspacePage::Plates
            && session.proof_shortcut(&ev)
        {
            ev.prevent_default();
            return;
        }
        if session.route.page.get_untracked() == WorkspacePage::Plates
            && session.plate.selected.get_untracked().is_some()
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
            session.annotations.temporary_pan.set(true);
        } else if (ev.ctrl_key() || ev.meta_key()) && ev.key().eq_ignore_ascii_case("z") {
            ev.prevent_default();
            if is_sam_tool(session.annotations.tool.get_untracked()) {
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
            if is_sam_tool(session.annotations.tool.get_untracked()) {
                session.redo_sam_prompt();
            }
        } else if matches!(ev.key().as_str(), "[" | "]" | "{" | "}")
            && is_sam_brush_tool(session.annotations.tool.get_untracked())
        {
            ev.prevent_default();
            let factor = if matches!(ev.key().as_str(), "[" | "{") {
                0.8
            } else {
                1.25
            };
            session
                .segmentation
                .brush_diameter
                .update(|diameter| *diameter = (*diameter * factor).clamp(2.0, 512.0));
        } else if matches!(ev.key().as_str(), "[" | "]" | "{" | "}")
            && session.features.selected_track.get_untracked().is_some()
        {
            ev.prevent_default();
            match ev.key().as_str() {
                "[" => session.step_track(-1),
                "]" => session.step_track(1),
                "{" => session.jump_lineage(false),
                _ => session.jump_lineage(true),
            }
        } else if ev.key() == "Escape" {
            session.annotations.dispatch(AnnotationCommand::ClearDraft);
            session.measurements.gate_polygon_draft.set(Vec::new());
            session
                .annotations
                .dispatch(AnnotationCommand::SelectTool(AnnotationTool::Pan));
        } else if ev.key() == "Enter"
            && session
                .measurements
                .gate_polygon_draft
                .get_untracked()
                .len()
                >= 3
        {
            session.set_polygon_gate(
                session.measurements.gate_polygon_draft.get_untracked(),
                ev.shift_key(),
            );
            session.measurements.gate_polygon_draft.set(Vec::new());
        } else if ev.key() == "Enter"
            && session.annotations.tool.get_untracked() == AnnotationTool::SamPolygon
        {
            session.finish_sam_polygon();
        } else if ev.key() == "Enter"
            && matches!(
                session.annotations.tool.get_untracked(),
                AnnotationTool::Polygon | AnnotationTool::Polyline
            )
        {
            session.finish_annotation_draft();
        } else if ev.key() == "Delete"
            && session.annotations.tool.get_untracked() == AnnotationTool::Select
        {
            if let Some(id) = session.annotations.selected.get_untracked() {
                session.delete_annotation(id);
            }
        }
    });
    window_event_listener(leptos::ev::keyup, move |ev| {
        if ev.key() == " " {
            session.annotations.temporary_pan.set(false);
        }
    });
    window_event_listener(leptos::ev::blur, move |_| {
        session.annotations.temporary_pan.set(false);
    });
    window_event_listener(leptos::ev::beforeunload, move |ev| {
        if session
            .annotations
            .layers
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
                    session.route.page.set(WorkspacePage::Datasets);
                    update_workspace_url(WorkspacePage::Datasets, None, None);
                }>"ROZT"</button>
                <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Plates on:click=move |_| session.show_plates()>
                    {move || format!("Plates ({})", session.catalog.get().plates.len())}
                </button>
                <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Analysis on:click=move |_| session.show_analysis()>
                    {move || format!("Analysis ({})", session.analysis.collections.get().len())}
                </button>
                <button class="tab" class:active=move || session.route.page.get() == WorkspacePage::Jobs on:click=move |_| session.show_jobs()>
                    {move || {
                        let jobs = session.job_store.jobs.get();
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
                        let label_name = name.clone();
                        let title_name = name.clone();
                        view! {
                            <span class="tab"
                                title=move || { let catalog = session.catalog.get(); dataset_tab_identity(&catalog.entries, &catalog.sources, &title_name).1 }
                                class:active=move || session.dataset.get().as_ref() == Some(&active_name) && session.route.page.get() == WorkspacePage::Dataset
                                on:click=move |_| session.open(open_name.clone())>
                                <span class="tab-name">{move || { let catalog = session.catalog.get(); dataset_tab_identity(&catalog.entries, &catalog.sources, &label_name).0 }}</span>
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
            <Show when=move || session.route.page.get() == WorkspacePage::Jobs fallback=move || view! {
                <Show when=move || session.route.page.get() == WorkspacePage::Analysis fallback=move || view! {
                <Show when=move || session.route.page.get() == WorkspacePage::Plates fallback=move || view! {
                    <Show when=move || session.dataset.get().is_some() && session.route.page.get() == WorkspacePage::Dataset fallback=move || view! { <FrontPage/> }>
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
                                    session.workspace.layers.get().into_iter()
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

mod analysis_components;
#[cfg(test)]
use analysis_components::preserve_analysis_display;
use analysis_components::AnalysisPage;
use analysis_components::RawPlaneSurface;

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

#[cfg(test)]
mod analysis_display_tests {
    use super::*;

    #[test]
    fn xy_lineage_pan_tool_reserves_clicks_for_cell_inspection() {
        assert!(implicitly_inspects_lineage(
            PanePreset::TwoDLineage,
            Plane::Xy,
            AnnotationTool::Pan,
            false,
        ));
        assert!(!implicitly_inspects_lineage(
            PanePreset::TwoDLineage,
            Plane::Xz,
            AnnotationTool::Pan,
            false,
        ));
        assert!(!implicitly_inspects_lineage(
            PanePreset::TwoDLineage,
            Plane::Xy,
            AnnotationTool::Rectangle,
            false,
        ));
        assert!(!implicitly_inspects_lineage(
            PanePreset::TwoDLineage,
            Plane::Xy,
            AnnotationTool::Pan,
            true,
        ));
    }

    #[test]
    fn interactive_previews_remain_visible_after_renderer_service_rate_is_exceeded() {
        use newvolim_protocol::FrameProgress;

        assert!(should_present_server_volume_frame(
            FrameProgress::Preview,
            false
        ));
        assert!(should_present_server_volume_frame(
            FrameProgress::Refining,
            true
        ));
        assert!(!should_present_server_volume_frame(
            FrameProgress::Refining,
            false
        ));
        assert!(should_present_server_volume_frame(
            FrameProgress::Final,
            false
        ));
    }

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
            instance_id: "image-0".into(),
            dataset_id: "image".into(),
            source_revision: "revision".into(),
            source_path: "/image".into(),
            name: "image".into(),
            visible: true,
            transform: newvolim_scene::LayerTransform::IDENTITY,
            source_transform: newvolim_scene::LayerTransform::IDENTITY,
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

    #[test]
    fn source_plan_identity_includes_server_and_canonical_placement() {
        let base = layer(vec![channel(0, Some("DAPI"), [0, 0, 255], [0.0, 255.0])]);
        let first = SourcePlanKey::new("https://one", "image", "r1", 0, vec![0], &[base.clone()]);
        let different_server =
            SourcePlanKey::new("https://two", "image", "r1", 0, vec![0], &[base.clone()]);
        let mut moved = base;
        moved.transform.translation[0] = 12.5;
        let different_placement =
            SourcePlanKey::new("https://one", "image", "r1", 0, vec![0], &[moved]);
        assert_ne!(first, different_server);
        assert_ne!(first, different_placement);
    }
}

/// A reusable image-view projection. It deliberately contains no cache: every pane obtains its
/// resources from the session's shared `DatasetResourcePool`, so extra analysis panes and tab
/// restoration cannot accidentally create isolated chunk caches.
#[derive(Clone)]
struct ImageViewState {
    descriptor: DatasetImageDescriptor,
    layers: RwSignal<Vec<LayerChannelSummary>>,
    windows: RwSignal<HashMap<(u64, usize), [f64; 2]>>,
    focus: RwSignal<[f64; 3]>,
    zoom: RwSignal<f64>,
    cut: RwSignal<u32>,
    timepoint: RwSignal<u32>,
    label_summaries: RwSignal<Vec<LabelSummary>>,
    label_preferences: RwSignal<HashMap<String, AnalysisLabelPreference>>,
}

#[derive(Clone)]
struct PlanePaneController {
    pane_id: PaneId,
    plane: Plane,
    image: ImageViewState,
}

mod catalog_components;
use catalog_components::auth_blocked;
use catalog_components::dataset_refused;
use catalog_components::FrontPage;
use catalog_components::LoginPage;

mod plate_components;
use plate_components::PlatesPage;

mod job_components;
use job_components::close_job_diagnostic_sections;
use job_components::dataset_ids_from_inputs;
use job_components::dataset_tab_identity;
use job_components::format_job_timestamp;
use job_components::job_dataset_inputs;
use job_components::job_state_name;
use job_components::save_catalog_expanded_paths;
use job_components::save_catalog_source;
use job_components::save_metadata_columns;
use job_components::save_open_datasets;
use job_components::saved_catalog_expanded_paths;
use job_components::saved_catalog_source;
use job_components::saved_metadata_columns;
use job_components::saved_open_datasets;
use job_components::JobsPage;

#[derive(Clone)]
struct ActiveLearningItem {
    area_id: String,
    area_name: String,
    class_name: String,
    priority: f64,
    reason: String,
}

#[derive(Clone, Debug, PartialEq)]
struct CollectionSourceDraft {
    dataset: String,
    table: String,
    identity_domain: String,
    radius_column: String,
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
                PaneContent::Slice(plane) => view! { <OrthoPaneLeaf plane=plane/> }.into_any(),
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
    let is_2d = move || {
        session
            .workspace
            .voxel_shape
            .get()
            .is_some_and(|shape| shape[2] == 1)
    };
    let pane_axis_sliders = move || session.pane_preset.get() == PanePreset::VolumeReview;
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
                <Show when=move || !pane_axis_sliders()>
                    <YAxisSlider/>
                </Show>
            </div>
            <Show when=move || !pane_axis_sliders() || session.workspace.timepoint_count.get().gt(&1)>
                <AxisSliders/>
            </Show>
            <Show when=move || session.pane_preset.get() != PanePreset::TwoDProfile>
                <LineProfilePanel/>
            </Show>
            <Show when=move||session.measurements.review_undo_toast.get().is_some()>
                {move||session.measurements.review_undo_toast.get().map(|(name,id)|{let restore_name=name.clone();view!{<div class="undo-toast"><span>{format!("Deleted {name} ID {id}")}</span><button on:click=move|_|session.mutate_object_review(restore_name.clone(),vec![id],ReviewOperation::Restore)>"Undo"</button><button aria-label="Dismiss" on:click=move|_|session.measurements.review_undo_toast.set(None)>"×"</button></div>}})}
            </Show>
            <div class="status-bar">
                <span class:busy=move || session.busy.get()>{move || if session.busy.get() { "●" } else { "○" }}</span>
                <span>{move || session.status.get()}</span>
                <Show when=move || session.measurements.feature_loading.get()>
                    <span class="readout busy">"Loading labels and detections…"</span>
                </Show>
                <Show when=move || session.annotations.loading.get()>
                    <span class="readout busy">{move || session.annotations.loading_count.get().map(|count| format!("Drawing {count} annotations…")).unwrap_or_else(|| "Loading annotations…".into())}</span>
                </Show>
                <span class="readout">{move || {
                    let c = session.workspace.crosshair.get();
                    match session.workspace.voxel_shape.get() {
                        Some(s) => format!("crosshair {} {} {} of {}×{}×{}", c[0], c[1], c[2], s[0], s[1], s[2]),
                        None => String::new(),
                    }
                }}</span>
                <Show when=move || !session.features.hovered_labels.get().is_empty()>
                    <span class="readout">{move || {
                        let position = session.features.hovered_label_position.get().map(|(plane, xyz)| {
                            format!("{} ({}, {}, {}) · ", plane.label(), xyz[0], xyz[1], xyz[2])
                        }).unwrap_or_default();
                        format!("{position}{}", session.features.hovered_labels.get().into_iter().map(|(layer, value)| {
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
    view! { <Show when=move||session.measurements.object_context_menu.get().is_some()>
        {move||session.measurements.object_context_menu.get().map(|menu|{let toggle_name=menu.object_name.clone();let inspect_name=menu.object_name.clone();let delete_name=menu.object_name.clone();let centroid=menu.centroid;let toggle_label=menu.label_only;let delete_label=menu.label_only;view!{
            <div class="object-context-menu" style:left=format!("{}px",menu.client[0]) style:top=format!("{}px",menu.client[1]) on:pointerleave=move|_|session.measurements.object_context_menu.set(None)>
                <div class="context-title">{format!("{} · ID {}",menu.object_name,menu.id)}</div>
                <button on:click=move|_|{let operation=if menu.toggled{ReviewOperation::Exclude}else{ReviewOperation::Include};if toggle_label {session.mutate_label_review(toggle_name.clone(),vec![menu.id],operation)} else {session.mutate_object_review(toggle_name.clone(),vec![menu.id],operation)};session.measurements.object_context_menu.set(None)}>{if menu.toggled{"Exclude"}else{"Include"}}</button>
                <button on:click=move|_|{session.centre_object(centroid);session.measurements.object_context_menu.set(None)}>"Centre in views"</button>
                <button disabled=menu.label_only on:click=move|_|{session.inspect_object_id(inspect_name.clone(),menu.id);session.measurements.object_context_menu.set(None)}>"Inspect measurements"</button>
                {(!menu.label_only&&session.features.tracking.get_untracked().iter().any(|set|set.detections==menu.object_name)).then(||{let include_name=menu.object_name.clone();let exclude_name=menu.object_name.clone();let select_name=menu.object_name.clone();view!{
                    <button on:click=move|_|{session.select_track_by_detection(select_name.clone(),menu.id);session.measurements.object_context_menu.set(None)}>"Select track"</button>
                    <button on:click=move|_|{session.review_whole_track(include_name.clone(),menu.id,ReviewOperation::Include);session.measurements.object_context_menu.set(None)}>"Include whole track"</button>
                    <button on:click=move|_|{session.review_whole_track(exclude_name.clone(),menu.id,ReviewOperation::Exclude);session.measurements.object_context_menu.set(None)}>"Exclude whole track"</button>
                }})}
                {menu.proof.clone().map(|proof|{
                    let selected=session.measurements.proofread.get_untracked().selected;
                    let readonly=session.readonly();
                    let can_split=session.features.label_layers.get_untracked().iter().find(|l|l.summary.name==proof.layer).is_some_and(|l|l.summary.has_region_graph||l.segment_map.as_ref().is_some_and(|m|m.region_graph));
                    let (p1,p2,p3,p4,p5)=(proof.clone(),proof.clone(),proof.clone(),proof.clone(),proof.clone());
                    view!{
                    <div class="context-title">{format!("Edit label · segment {}",proof.segment)}</div>
                    <button on:click=move|_|{session.measurements.proofread.update(|s|s.layer=Some(p1.layer.clone()));session.select_proof_segment(p1.layer.clone(),p1.segment);session.measurements.object_context_menu.set(None)}>"Select segment"</button>
                    <button on:click=move|_|{session.measurements.proofread.update(|s|s.layer=Some(p2.layer.clone()));session.isolate_proof_segment(p2.layer.clone(),p2.segment);session.measurements.object_context_menu.set(None)}>"Isolate segment"</button>
                    <button disabled=readonly||selected.is_none_or(|s|s==proof.segment) title=selected.map_or("Select a segment first".to_owned(),|s|format!("Merge segment {} into selected segment {s}",proof.segment))
                        on:click=move|_|{session.merge_with_selected(p3.layer.clone(),p3.segment);session.measurements.object_context_menu.set(None)}>"Merge with selected segment"</button>
                    <button disabled=readonly||!can_split title="Start splitting this segment with this point as a part A seed"
                        on:click=move|_|{session.start_split_at(p4.layer.clone(),p4.segment,p4.xyz);session.measurements.object_context_menu.set(None)}>"Split segment here…"</button>
                    <button disabled=readonly title="Move the fragment under the pointer into a new segment"
                        on:click=move|_|{session.proof_detach(p5.layer.clone(),p5.xyz);session.measurements.object_context_menu.set(None)}>"Detach this fragment"</button>
                }})}
                <button class="danger" on:click=move|_|{if delete_label {session.mutate_label_review(delete_name.clone(),vec![menu.id],ReviewOperation::Delete)} else {session.mutate_object_review(delete_name.clone(),vec![menu.id],ReviewOperation::Delete)};session.measurements.object_context_menu.set(None)}>"Delete object"</button>
            </div>
        }})}
    </Show> }
}

#[component]
fn SamAreaContextMenuView() -> impl IntoView {
    let session = expect_context::<Session>();
    view! { <Show when=move || session.segmentation.area_context_menu.get().is_some()>
        {move || session.segmentation.area_context_menu.get().map(|menu| {
            let activate_id = menu.id.clone();
            let delete_id = menu.id.clone();
            let point_index = menu.point_index;
            let active = session
                .segmentation.work_area
                .get_untracked()
                .is_some_and(|area| area.id == menu.id);
            view! {
                <div class="object-context-menu" style:left=format!("{}px", menu.client[0])
                    style:top=format!("{}px", menu.client[1])
                    on:pointerleave=move |_| session.segmentation.area_context_menu.set(None)>
                    <div class="context-title">{format!("SAM area · {}", menu.name)}</div>
                    <Show when=move || point_index.is_some()>
                        <button class="danger" on:click=move |_| {
                            if let Some(index) = point_index {
                                session.delete_sam_point(index);
                            }
                            session.segmentation.area_context_menu.set(None);
                        }>"Delete point"</button>
                    </Show>
                    <button disabled=active on:click=move |_| {
                        session.select_sam_work_area(Some(activate_id.clone()));
                        session.segmentation.area_context_menu.set(None);
                    }>{if active { "Active work area" } else { "Make active" }}</button>
                    <button class="danger" on:click=move |_| {
                        session.segmentation.area_context_menu.set(None);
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
        <Show when=move || session.measurements.line_profile.get().is_some()>
            {move || {
                let Some(profile) = session.measurements.line_profile.get() else {
                    return view! { <span></span> }.into_any();
                };
                let channel_views = session.workspace.layers.get().first().map(|layer| layer.channels.clone())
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
                    let normalized = session.measurements.profile_normalize.get();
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
                                <button class="profile-normalize" class:active=move || session.measurements.profile_normalize.get()
                                    aria-pressed=move || session.measurements.profile_normalize.get().to_string()
                                    title="Scale each channel by its own largest profile intensity"
                                    on:click=move |_| session.measurements.profile_normalize.update(|value| *value = !*value)>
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

mod raw_plane_components;
use raw_plane_components::annotation_geometry;
use raw_plane_components::annotation_svg_path;
use raw_plane_components::annotation_z_fade;
use raw_plane_components::build_raw_plane_tiles;
use raw_plane_components::closest_annotation_edge;
use raw_plane_components::fetch_chunk_requests;
use raw_plane_components::implicitly_inspects_lineage;
use raw_plane_components::is_rectangle_annotation;
use raw_plane_components::move_annotation_drag;
use raw_plane_components::present_raw_plane_tiles;
use raw_plane_components::progressive_raw_plane_tiles;
use raw_plane_components::raw_plane_display_key;
use raw_plane_components::reproject_raw_plane_tiles;
use raw_plane_components::selected_handle;
use raw_plane_components::RawPlaneCanvas;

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
    /// Owning layer of a landmark hit. Landmark IDs are layer-local, so selecting by ID without
    /// this would silently target the wrong layer or nothing at all.
    annotation_layer: Option<u64>,
}

#[derive(Clone)]
enum RawTextureValues {
    Source(Arc<SourceChunkValues>),
    Label(Option<Arc<[u32]>>),
}

#[derive(Clone)]
struct RawChunkCache(Rc<RefCell<ResourceCache<RawChunkKey, Arc<SourceChunkValues>>>>);

#[derive(Clone)]
struct RawChunkRequest {
    source: newvolim_residency::ChunkRequest,
    plane: Plane,
    source_cut: u32,
    /// Squared screen-plane distance from the view focus, used only for progressive scheduling.
    priority: f64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RawChunkKey {
    source: newvolim_residency::ChunkKey,
    plane: u8,
    source_cut: u32,
}

impl RawChunkCache {
    fn new(budget: usize) -> Self {
        Self(Rc::new(RefCell::new(ResourceCache::new(
            budget,
            |values| values.byte_len(),
        ))))
    }

    fn key(request: &RawChunkRequest) -> RawChunkKey {
        RawChunkKey {
            source: newvolim_residency::ChunkCache::key(&request.source),
            plane: request.plane.index() as u8,
            source_cut: request.source_cut,
        }
    }

    fn get(&self, request: &RawChunkRequest) -> Option<Arc<SourceChunkValues>> {
        let key = Self::key(request);
        self.0.borrow_mut().get_cloned(&key)
    }

    fn contains(&self, request: &RawChunkRequest) -> bool {
        let key = Self::key(request);
        self.0.borrow().contains(&key)
    }

    fn claim_fetch(
        &self,
        request: &RawChunkRequest,
    ) -> Option<FetchClaim<RawChunkKey, Arc<SourceChunkValues>>> {
        let key = Self::key(request);
        ResourceCache::claim_shared(&self.0, key)
    }

    fn is_in_flight(&self, request: &RawChunkRequest) -> bool {
        self.0.borrow().is_in_flight(&Self::key(request))
    }

    fn insert(&self, request: &RawChunkRequest, values: SourceChunkValues) {
        let key = Self::key(request);
        self.0.borrow_mut().insert(key, Arc::new(values));
    }

    async fn wait_for_fetch(&self, request: &RawChunkRequest) -> bool {
        ResourceCache::wait_shared(&self.0, Self::key(request)).await
    }

    fn pin(&self, request: &RawChunkRequest) -> PinGuard<RawChunkKey, Arc<SourceChunkValues>> {
        ResourceCache::pin_shared(&self.0, Self::key(request))
    }
}

#[derive(Clone)]
struct RawPlaneTile {
    key: String,
    values: RawTextureValues,
    width: u32,
    height: u32,
    /// Level-zero voxel bounds in the plane's horizontal/vertical axes. Keeping geometry apart
    /// from texture identity lets a cached adjacent pyramid level follow the camera immediately.
    /// Origin and U/V vectors in reference level-zero voxel coordinates.
    world_frame: [f64; 6],
    /// Origin and U/V vectors in device pixels.
    screen_frame: [f32; 6],
    window: [f32; 2],
    color: [f32; 3],
    opacity: f32,
    inverted: bool,
    uv_rect: [f32; 4],
    outline: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct RawPlaneIdentity {
    dataset: String,
    source_revision: String,
    plane: Plane,
    timepoint: u32,
    cut: u32,
    display_key: String,
}

#[derive(Clone)]
struct PresentedRawPlane {
    identity: RawPlaneIdentity,
    tiles: Vec<RawPlaneTile>,
}

#[derive(Clone)]
struct RawPlaneState {
    origin: String,
    dataset: String,
    source_revision: String,
    label_revision: u64,
    shape_xyz: [u32; 3],
    pyramid_shapes_xyz: Vec<[u32; 3]>,
    spacing_xyz: [f64; 3],
    layers: Vec<LayerChannelSummary>,
    windows: HashMap<(u64, usize), [f64; 2]>,
    focus: [f64; 3],
    zoom: f64,
    timepoint: u32,
    batch_generation: u64,
    cache: RawChunkCache,
    labels: Vec<RawLabelLayer>,
    label_cache: Rc<RefCell<RawLabelTileCache>>,
    source_plan_cache: Rc<RefCell<RawSourcePlanCache>>,
}

#[derive(Clone)]
struct RawLabelLayer {
    summary: LabelSummary,
    opacity: f32,
    outline: bool,
    isolate: bool,
    selected: HashSet<u64>,
    hovered: HashSet<u64>,
    color_domain: Option<ngff_label_map::DomainId>,
    identity_generation: Option<String>,
}

mod ortho_components;
use ortho_components::OrthoPaneLeaf;

mod overlay_components;
use overlay_components::apply_sam_preview_corrections;
use overlay_components::draw_object_overlay;
use overlay_components::draw_sam_mask_preview;
use overlay_components::rasterize_sam_mask_tiles;
use overlay_components::sam_mask_svg_path;
use overlay_components::sam_mask_value_at;
use overlay_components::sam_prompts_can_preview;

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

mod gating_volume_components;
use gating_volume_components::axis_slider;
use gating_volume_components::gateable_columns;
use gating_volume_components::object_point_matches_gate;
use gating_volume_components::ui_point_in_polygon;
use gating_volume_components::AxisSliders;
use gating_volume_components::GatePanel;
use gating_volume_components::VolumePane;
use gating_volume_components::YAxisSlider;

mod sidebar_components;
use sidebar_components::BuildPyramidAction;
use sidebar_components::LayerCard;
use sidebar_components::MoviePane;
use sidebar_components::Sidebar;

#[derive(Clone)]
struct MetadataDraftRow {
    key: String,
    kind: String,
    value: String,
    display_name: String,
    unit: String,
    description: String,
}

mod metadata_components;
use metadata_components::metadata_property_text;
use metadata_components::BulkMetadataEditor;
use metadata_components::ImageMetadataEditor;

mod channel_components;
use channel_components::ChannelColorPicker;
use channel_components::ChannelRow;
use channel_components::ContrastRange;
