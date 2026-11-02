//! The page: session state, the server connection, and the components.
//!
//! Layout follows `omezarr_viewers-rs`: a tab strip, then the viewer shell (floating tool
//! strip, the 2×2 grid of XY / XZ / YZ slices and the orientation box — or one pane alone —
//! axis sliders, a status line) beside a sidebar of layer cards. All state is a set of signals
//! in [`Session`], and every server interaction is latest-only: while a frame is in flight a
//! newer camera or crosshair only marks the kind dirty, and the reply triggers the next
//! request, so the page never queues more work than the renderer can drain.

use std::rc::Rc;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    sync::Arc,
};

use self::feature_store::{FeatureCommand, FeatureDomainCommand, FeatureEffects};
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    BinaryRenderVolume, BinaryRetireVolumeScene, BinarySetVolumeScene, BinaryVolumeFrame,
    BuildCollectionJob, BuildPyramidJob, CellposeJob, FrameSocketBinaryCommand, JobDefinition,
    JobProjectionEvent, RegisterMergeJob, RenderMovieJob, SamWholeImageJob, StardistJob,
    TrainSamDecoderJob, VolumeScene,
};
use newvolim_scene::qupath::{Annotation, Geometry, ObjectType, Plane as AnnotationPlane};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::api;
use crate::api::{
    api_origin, color_hex, drag_orientation, normalize_profile_channels, normalized_focus_xyz,
    roll_orientation, AnnotationClassDefinition, AnnotationClassSchema, AuthSession, Axis3,
    ChannelEdit, ChannelStateInput, CollectionRangePredicate, DatasetImageDescriptor, FrameGate,
    GateClause, GateDefinition, GatePlotKind, GatePlotResponse, ImageInstanceAddRequest,
    ImageInstanceOrderEdit, JobLifecycleState, JobOutputTarget, LabelSummary, LayerChannelSummary,
    LineProfileResponse, ObjectRef, OrthogonalPlane, PaneTrails, PersistedUiCapability,
    PolygonGate, ProfileSample, RangeGate, ReviewOperation, SavedGateClause, SavedGateDefinition,
    SourceChunkValues, TimeSelectionPolicy, TrackGate, TrackStat,
};
use crate::catalog::{
    CatalogProjection, CatalogQuery, CatalogRowKind, CatalogStore, CatalogTreeState,
    MetadataOperator, MetadataPredicate,
};
use crate::catalog_choices::{
    catalog_job_definition, image_dataset_choices, job_kind_for_definition,
    selected_image_dataset_ids,
};
use crate::cube::CubeView;
use crate::dataset_workspace::{
    DatasetCommand, DatasetTabId, DatasetTabKey, DatasetWorkspaceIdentity, DomainCommandIdentity,
    WorkspaceDomain,
};
use crate::lifecycle::{CancellationToken, RequestToken, ResourcePhase};
use crate::navigation::{VoxelFocus, VoxelIndex};
use crate::plane_loading::{PlaneRetryState, RawChunkCache, RawChunkKey, RawChunkRequest};
use crate::request_store::{
    AnalysisConnectionAuthority, AnalysisQueryKey, AnalysisStore, PlateDisplayKey,
};
use crate::resource_cache::PinGuard;
pub use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use crate::workspace_route::{WorkspacePage, WorkspaceRoute};

mod core;
mod features;
mod services;
mod view;

use crate::ui_capabilities::{project_persisted, CapabilityProjection};
use core::{image_group, request_authority, route_store};
use features::annotations::{
    editors as annotation_editors, instance_annotations, instance_overlays, placement,
    vessel_tracing,
};
use features::labels::proofread;
use features::tracking::view as tracking_view;
use features::{capability, compiled_capabilities, UiCapability, UiCapabilityClass};
use services::{
    analysis_store, annotation_store, catalog_view_store, dataset_workspace, feature_store,
    http_client, measurement_store, placement_store, plane_cache, plane_viewport, plate_store,
    presentation_store, render_store, scene_mutation, segmentation_store,
};
use view::{ribbon, surface_controls};

use crate::overlay_colors::assign_distinct_colors;
use crate::plane_mapping::PlaneLayerMapping;
use analysis_store::{AnalysisCommand, AnalysisDomainStore, AnalysisImageRequestKey};
use annotation_store::{AnnotationCommand, AnnotationDomainStore};
use catalog_view_store::{CatalogViewCommand, CatalogViewStore};
use dataset_workspace::DatasetWorkspace;
use dataset_workspace::VolumeChannelMode;
use feature_store::{FeatureDomainStore, LayerId};
use http_client::*;
use image_group::ImageGroupControls;
use instance_annotations::{AnnotationSourceControl, PeerAnnotations};
use instance_overlays::{InstanceOverlayPlane, InstanceOverlaysControl};
use measurement_store::{
    GateTransition, MeasurementCommand, MeasurementDomainStore, ProfileTransition,
    ProofreadTransition,
};
use newvolim_protocol::LabelPaintConflictPolicy;
use placement::{effective_placement, PlacementControls};
use placement_store::{PlacementCommand, PlacementDomainStore};
use plane_cache::{
    RawLabelTileCache, RawLabelTileKey, RawSourcePlanCache, SharedPlaneCaches, SourcePlanKey,
};
use plane_viewport::PlaneViewport;
#[cfg(feature = "ui-page-plates")]
use plate_store::PlateDisplayMode;
use plate_store::{PlateCommand, PlateDomainStore};
use presentation_store::{PresentationCommand, PresentationDomainStore};
use proofread::{ProofContext, ProofTool, ProofreadState, SeedSide};
use render_store::{PaneRenderSession, RenderCommand, RenderStore};
use route_store::{RouteCommand, RouteStore};
use scene_mutation::{SceneMutation, SceneMutationTicket};
use segmentation_store::{SamPromptEdit, SegmentationCommand, SegmentationDomainStore};
use services::PendingJobSubmission;
use surface_controls::SurfaceControls;
use tracking_view::{
    is_identity_column, GateScopeControls, SeriesMode, SeriesState, TrackScope, TrackSelection,
    TrackingControls, TrailSettings,
};
#[cfg(feature = "ui-pane-tracking")]
use tracking_view::{LineagePanel, TimeSeriesPanel};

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

#[derive(Clone, Debug)]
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
        crate::ui_capabilities::capability(crate::ui_capabilities::UiCapability::Tool(self)).label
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

pub use core::Camera;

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
pub enum GatePlotSpec {
    Histogram {
        x: String,
    },
    Scatter {
        x: String,
        y: String,
        color: Option<String>,
    },
}

impl GatePlotSpec {
    fn kind(&self) -> GatePlotKind {
        match self {
            Self::Histogram { .. } => GatePlotKind::Histogram,
            Self::Scatter { .. } => GatePlotKind::Scatter,
        }
    }

    fn x(&self) -> &str {
        match self {
            Self::Histogram { x } | Self::Scatter { x, .. } => x,
        }
    }

    fn y(&self) -> Option<&str> {
        match self {
            Self::Histogram { .. } => None,
            Self::Scatter { y, .. } => Some(y),
        }
    }

    fn color(&self) -> Option<&str> {
        match self {
            Self::Histogram { .. } => None,
            Self::Scatter { color, .. } => color.as_deref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GateEditorState {
    pub object_name: String,
    pub plot: GatePlotSpec,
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

use features::labels::ui_state as label_ui_state;
use features::measurements::{object_ui_state, ui_state as measurement_ui_state};
use label_ui_state::LabelUiState;
use label_ui_state::{FeatureManifestSnapshot, LayerPresentation, LayerRuntime};

/// The two clicks of the segment merge tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePick {
    /// Waiting for the first segment.
    First,
    /// The first segment was picked; the next click names the one to merge it with.
    Second(u64),
}

use object_ui_state::ObjectUiState;
use object_ui_state::{
    ObjectManifestSnapshot, ObjectPresentation, ObjectRuntime, SelectedObjectRecord,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectDisplayMode {
    All,
    Toggled,
    Gated,
}

fn selected_object_id(layer: &ObjectUiState) -> Option<u64> {
    layer.selected.as_ref().map(|selected| selected.id)
}

fn typed_object_record(
    summary: &crate::api::ObjectSummary,
    values: serde_json::Value,
) -> Option<SelectedObjectRecord> {
    let value = summary
        .identity_column
        .as_deref()
        .and_then(|column| values.get(column))
        .or_else(|| values.get("id"))
        .or_else(|| values.get("label_id"))?;
    let id = value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))?;
    Some(SelectedObjectRecord { id, values })
}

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

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DatasetResourceKey {
    authority: crate::dataset_workspace::DatasetAuthority,
}

#[derive(Clone)]
struct DatasetResource {
    descriptor: Option<DatasetImageDescriptor>,
    raw_chunks: RawChunkCache,
    label_tiles: RawLabelTileCache,
    source_plans: RawSourcePlanCache,
}

use core::render_identity;
use dataset_resource_pool::DatasetResourcePool;
use render_identity::*;
use services::{dataset_resource_pool, dataset_tab_session, session};

#[derive(Clone)]
struct PendingImageView {
    dataset: crate::catalog::CatalogDatasetKey,
    authority: crate::dataset_workspace::DatasetAuthority,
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
    presentation_key: VolumePresentationKey,
    markers: Option<(u64, u64)>,
}

/// Exact display recipe of a raw plane, distinct from source-chunk identity.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct PlaneDisplayKey {
    channels: Vec<PlaneChannelDisplayKey>,
    labels: Vec<PlaneLabelDisplayKey>,
    label_content_revision: u64,
    label_presentation_revision: u64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct PlaneChannelDisplayKey {
    layer_id: u64,
    instance_id: String,
    dataset_id: String,
    publication: newvolim_protocol::PinnedDatasetVersion,
    source_revision: String,
    source_index: usize,
    visible: bool,
    enabled: bool,
    color: [u8; 3],
    window: [u64; 2],
    opacity: u32,
    inverted: bool,
    rotation: [u64; 4],
    translation: [u64; 3],
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct PlaneLabelDisplayKey {
    name: String,
    opacity: u32,
    outline: bool,
    isolate: bool,
    selected: Vec<u64>,
    hovered: Vec<u64>,
    color_domain: Option<ngff_label_map::DomainId>,
    identity_generation: Vec<(String, u64)>,
}

enum VolumeFramePresentation {
    Drawn { decode_ms: f64, draw_ms: f64 },
    Superseded,
    CanvasPending,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct WorkspaceRequestIdentity {
    connection_generation: u64,
    origin: String,
    route_name: String,
    workspace: DatasetWorkspaceIdentity,
    tab_id: DatasetTabId,
    owner_token: CancellationToken,
}

#[derive(Clone, Debug)]
struct VolumeRequestStart {
    request_id: u64,
    lifecycle_token: RequestToken,
    owner_token: CancellationToken,
    presentation_key: VolumePresentationKey,
    /// Timestamp of the most recent input which selected this camera, before RAF coalescing.
    input_started_ms: f64,
    started_ms: f64,
    interactive: bool,
    scale: f64,
    profile_key: VolumeProfileKey,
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

use dataset_tab_session::DatasetRuntimeCommand;
pub use session::Session;
use session::SessionUiCommand;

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
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
) -> Result<(), String> {
    fetch_chunk_requests(
        origin,
        dataset,
        client.cache(),
        missing,
        batch_generation,
        render_client,
        render_stream,
    )
    .await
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

fn save_pane_preset(
    preset: PanePreset,
    mode: ViewMode,
    restored: Option<PersistedUiCapability>,
) -> PersistedUiCapability {
    let spec = capability(UiCapability::Pane(preset));
    let view_mode = match mode {
        ViewMode::Grid => "grid",
        ViewMode::Xy => "xy",
        ViewMode::Xz => "xz",
        ViewMode::Yz => "yz",
        ViewMode::Volume => "volume",
    };
    let mut envelope = restored
        .filter(|saved| saved.id == spec.id && saved.version == spec.version)
        .unwrap_or_else(|| PersistedUiCapability {
            id: spec.id.into(),
            version: spec.version,
            settings: serde_json::Value::Object(Default::default()),
        });
    if !envelope.settings.is_object() {
        envelope.settings = serde_json::Value::Object(Default::default());
    }
    let settings = envelope
        .settings
        .as_object_mut()
        .expect("object assigned above");
    settings.insert(
        "viewMode".into(),
        serde_json::Value::String(view_mode.into()),
    );
    envelope
}

fn apply_saved_pane(session: Session, saved: PersistedUiCapability) {
    match project_persisted(saved.clone()) {
        CapabilityProjection::Available(spec) => {
            let UiCapability::Pane(pane) = spec.capability else {
                return;
            };
            session.set_pane_preset(pane);
            session
                .presentation_store()
                .apply(PresentationCommand::RestoredPaneSelected(saved.clone()));
            let mode = saved
                .settings
                .get("viewMode")
                .and_then(|value| value.as_str());
            match mode {
                Some("xz") => session.set_view_mode(ViewMode::Xz),
                Some("yz") => session.set_view_mode(ViewMode::Yz),
                Some("volume") => session.set_view_mode(ViewMode::Volume),
                Some("xy") => session.set_view_mode(ViewMode::Xy),
                _ => {}
            }
        }
        CapabilityProjection::Unavailable { persisted, .. } => {
            session
                .presentation_store()
                .apply(PresentationCommand::UnavailablePaneSelected(Some(
                    persisted,
                )))
        }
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

pub use app_component::App;
use view::app_component;

#[cfg(feature = "ui-page-analysis")]
use analysis_components::AnalysisPage;
#[cfg(feature = "ui-page-analysis")]
use features::analysis::components as analysis_components;
#[cfg(test)]
use features::analysis::display_state::preserve_analysis_display;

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
            publication: newvolim_protocol::PinnedDatasetVersion::try_from(
                newvolim_protocol::DatasetVersion(1),
            )
            .unwrap(),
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
    dataset_route: String,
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

use catalog_components::auth_blocked;
use catalog_components::dataset_refused;
use catalog_components::FrontPage;
use catalog_components::LoginPage;
use view::catalog_components;

#[cfg(feature = "ui-page-plates")]
use features::plates::components as plate_components;
#[cfg(feature = "ui-page-plates")]
use plate_components::PlatesPage;

use features::jobs::components as job_components;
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
#[cfg(feature = "ui-page-jobs")]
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

use view::workspace_components;
use workspace_components::format_gate_axis_value;
use workspace_components::measurement_color;
use workspace_components::measurement_lut_color;
use workspace_components::measurement_lut_gradient;
use workspace_components::profile_length_label;
use workspace_components::ViewerShell;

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
use raw_plane_components::RawPlaneSurface;
use view::raw_plane_components;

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
struct RawPlaneTile {
    key: RawTextureKey,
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

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum RawTextureKey {
    Source {
        chunk: RawChunkKey,
        local_cut: u32,
    },
    Label {
        tile: RawLabelTileKey,
        presentation_revision: u64,
    },
}

impl RawTextureKey {
    fn webgl_key(&self) -> String {
        format!("{self:?}")
    }
}

#[derive(Clone, PartialEq, Eq)]
struct RawPlaneIdentity {
    tab_id: DatasetTabId,
    origin: String,
    dataset: String,
    publication: newvolim_protocol::PinnedDatasetVersion,
    source_revision: String,
    plane: Plane,
    timepoint: u32,
    cut: u32,
    display_key: PlaneDisplayKey,
}

#[derive(Clone)]
struct PresentedRawPlane {
    identity: RawPlaneIdentity,
    tiles: Vec<RawPlaneTile>,
}

#[derive(Clone)]
struct RawPlaneState {
    tab_id: DatasetTabId,
    origin: String,
    dataset: String,
    canonical_dataset_id: newvolim_protocol::CanonicalDatasetId,
    publication: newvolim_protocol::PinnedDatasetVersion,
    source_revision: String,
    render_client: newvolim_protocol::RenderClientId,
    label_content_revision: u64,
    label_presentation_revision: u64,
    shape_xyz: [u32; 3],
    pyramid_shapes_xyz: Vec<[u32; 3]>,
    spacing_xyz: [f64; 3],
    layers: Vec<LayerChannelSummary>,
    windows: HashMap<(u64, usize), [f64; 2]>,
    focus: [f64; 3],
    zoom: f64,
    timepoint: u32,
    batch_generation: u64,
    render_stream: newvolim_protocol::RenderStreamId,
    owner_token: Option<CancellationToken>,
    cache: RawChunkCache,
    labels: Vec<RawLabelLayer>,
    label_cache: RawLabelTileCache,
    source_plan_cache: RawSourcePlanCache,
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
    identity_generation: Option<ngff_label_map::Generation>,
}

use ortho_components::OrthoPaneLeaf;
use view::ortho_components;

use overlay_components::apply_sam_preview_corrections;
use overlay_components::draw_object_overlay;
use overlay_components::draw_sam_mask_preview;
use overlay_components::rasterize_sam_mask_tiles;
use overlay_components::sam_mask_svg_path;
use overlay_components::sam_mask_value_at;
use overlay_components::sam_prompts_can_preview;
use view::overlay_components;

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

use features::measurements::gating_view as gating_volume_components;
use gating_volume_components::axis_slider;
use gating_volume_components::gateable_columns;
use gating_volume_components::object_point_matches_gate;
use gating_volume_components::ui_point_in_polygon;
use gating_volume_components::AxisSliders;
#[cfg(feature = "ui-pane-gating")]
use gating_volume_components::GatePanel;
use gating_volume_components::VolumePane;
use gating_volume_components::YAxisSlider;

use sidebar_components::BuildPyramidAction;
use sidebar_components::LayerCard;
#[cfg(feature = "ui-pane-movies")]
use sidebar_components::MoviePane;
use sidebar_components::Sidebar;
use view::sidebar_components;

#[derive(Clone)]
struct MetadataDraftRow {
    key: String,
    kind: String,
    value: String,
    display_name: String,
    unit: String,
    description: String,
}

use metadata_components::metadata_property_text;
use metadata_components::BulkMetadataEditor;
use metadata_components::ImageMetadataEditor;
use view::metadata_components;

use channel_components::ChannelColorPicker;
use channel_components::ChannelRow;
use channel_components::ContrastRange;
use view::channel_components;
