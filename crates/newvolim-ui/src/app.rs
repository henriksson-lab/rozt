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

mod application;
mod core;
mod features;
mod services;
mod view;

use crate::ui_capabilities::{project_persisted, CapabilityProjection};
use core::workspace_request::WorkspaceRequestIdentity;
use core::{catalog_persistence, image_group, job_support, request_authority, route_store};
#[cfg(feature = "ui-ribbon-vessel")]
use features::annotations::vessel_tracing;
use features::annotations::{
    editors as annotation_editors, instance_annotations, instance_overlays, placement,
};
use features::labels::proofread;
use features::tracking::state as tracking_state;
#[cfg(any(
    feature = "ui-ribbon-tracking",
    feature = "ui-pane-gating",
    feature = "ui-pane-tracking",
    feature = "ui-overlay-tracking"
))]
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
use annotation_store::{AnnotationCommand, AnnotationDomainStore, AnnotationViewStyle};
use catalog_view_store::{CatalogViewCommand, CatalogViewStore};
use dataset_workspace::DatasetWorkspace;
use dataset_workspace::VolumeChannelMode;
use feature_store::{FeatureDomainStore, LayerId};
use http_client::*;
use image_group::ImageGroupControls;
use instance_annotations::{AnnotationSourceControl, PeerAnnotations};
use instance_overlays::{InstanceOverlayPlane, InstanceOverlaysControl};
use measurement_store::{
    GateTransition, LineProfileView, MeasurementCommand, MeasurementDomainStore, ProfileTransition,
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
use services::job_store::PyramidJobView;
use services::socket::Socket;
use services::PendingJobSubmission;
use surface_controls::SurfaceControls;
use tracking_state::{
    is_identity_column, SeriesMode, SeriesState, TrackScope, TrackSelection, TrailSettings,
};
#[cfg(feature = "ui-pane-gating")]
use tracking_view::GateScopeControls;
#[cfg(feature = "ui-overlay-tracking")]
use tracking_view::TrackingControls;
#[cfg(feature = "ui-pane-tracking")]
use tracking_view::{LineagePanel, TimeSeriesPanel};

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
const RAW_CHUNK_CACHE_BYTES: usize = 256 * 1024 * 1024;
// Start with four centre-first fragments so a cold pane obtains useful pixels promptly, then
// amortize HTTP/session/packing overhead over a larger bulk request. A fixed tiny batch made a
// 50-chunk side plane pay the route overhead 13 times; a fixed large batch delayed first paint.
/// Coalesce wheel/pan bursts before starting immutable chunk I/O. Cached tiles are still drawn
/// immediately; only a generation which remains current may create new server work.
pub(in crate::app) use crate::workspace_presentation::{
    PaneContent, PaneId, PaneLayout, PaneSplitId, Renderer, SplitAxis, ViewMode,
};

impl AnnotationTool {
    fn label(self) -> &'static str {
        crate::ui_capabilities::capability(crate::ui_capabilities::UiCapability::Tool(self)).label
    }
}

mod tool_icon;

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

pub(in crate::app) use crate::measurement_gate::{
    GateEditorState, GatePlotSpec, MeasurementLut, ObjectDisplayMode,
};

use features::labels::ui_state as label_ui_state;
use features::measurements::{object_ui_state, ui_state as measurement_ui_state};
use label_ui_state::LabelUiState;
use label_ui_state::{FeatureManifestSnapshot, LayerPresentation, LayerRuntime};

use object_ui_state::ObjectUiState;
use object_ui_state::{
    ObjectManifestSnapshot, ObjectPresentation, ObjectRuntime, SelectedObjectRecord,
};

use object_ui_state::{object_supports_cut, selected_object_id};

pub use measurement_ui_state::MeasurementUiState;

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

use application::session;
use core::render_identity;
use dataset_resource_pool::DatasetResourcePool;
use render_identity::*;
use services::{dataset_resource_pool, dataset_tab_session};

/// UI name retained while the implementation migrates to the shared protocol vocabulary.
pub type Plane = OrthogonalPlane;

/// Two-dimensional label sources have no Z samples and therefore expose only their XY plane.
use core::plane_support::label_supports_plane;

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

use core::job_support::BUILD_PYRAMID_DEFINITION;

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

enum VolumeFramePresentation {
    Drawn { decode_ms: f64, draw_ms: f64 },
    Superseded,
    CanvasPending,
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
pub(in crate::app) use session::Session;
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
use crate::lifecycle::is_unrenderable_message;

/// The refusal itself, without whatever transport prefix an HTTP error put before it.
fn unrenderable_text(message: &str) -> String {
    ["Cannot render 3D:", "Cannot render 2D:"]
        .iter()
        .find_map(|prefix| message.find(prefix))
        .map(|start| message[start..].to_owned())
        .unwrap_or_else(|| message.to_owned())
}

use services::http_client::js_error;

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
                .resources
                .presentation()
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
        CapabilityProjection::Unavailable { persisted, .. } => session
            .resources
            .presentation()
            .apply(PresentationCommand::UnavailablePaneSelected(Some(
                persisted,
            ))),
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

use crate::workspace_route::show_share_link;

use crate::workspace_route::update_workspace_url;

use crate::workspace_route::open_jobs_launch_url;

/// A pane's size in physical pixels: the renderer's targets are sized in device pixels.
use view::browser_geometry::{css_display_size, physical_size};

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

use view::input_policy::keyboard_event_edits_field;

// ---- components ---------------------------------------------------------------------------

pub use app_component::App;
use view::app_component;

#[cfg(feature = "ui-page-analysis")]
use analysis_components::AnalysisPage;
#[cfg(feature = "ui-page-analysis")]
use features::analysis::components as analysis_components;
#[cfg(test)]
use features::analysis::display_state::preserve_analysis_display;

#[cfg(test)]
mod analysis_display_tests {
    use super::*;
    use newvolim_protocol::ChannelSummary;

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
            transform: newvolim_protocol::LayerTransformValue::IDENTITY,
            source_transform: newvolim_protocol::LayerTransformValue::IDENTITY,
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

use catalog_components::auth_blocked;
use catalog_components::dataset_refused;
use catalog_components::FrontPage;
use catalog_components::LoginPage;
use view::catalog_components;

#[cfg(feature = "ui-page-plates")]
use features::plates::components as plate_components;
#[cfg(feature = "ui-page-plates")]
use plate_components::PlatesPage;

use catalog_persistence::{
    dataset_tab_identity, save_catalog_expanded_paths, save_catalog_source, save_metadata_columns,
    save_open_datasets, saved_catalog_expanded_paths, saved_catalog_source, saved_metadata_columns,
    saved_open_datasets,
};
#[cfg(feature = "ui-page-jobs")]
use features::jobs::components as job_components;
#[cfg(feature = "ui-page-jobs")]
use job_components::JobsPage;
use job_support::{
    close_job_diagnostic_sections, dataset_ids_from_inputs, format_job_timestamp,
    job_dataset_inputs, job_state_name,
};

use view::workspace_components;
use workspace_components::format_gate_axis_value;
use workspace_components::measurement_color;
use workspace_components::measurement_lut_color;
use workspace_components::measurement_lut_gradient;
use workspace_components::profile_length_label;
use workspace_components::ViewerShell;

use core::annotation_geometry::{annotation_geometry, annotation_svg_path};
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

use ortho_components::OrthoPaneLeaf;
use view::ortho_components;

use core::sam_mask_raster::rasterize_sam_mask_tiles;
use core::sam_mask_raster::sam_prompts_can_preview;
use overlay_components::apply_sam_preview_corrections;
use overlay_components::draw_object_overlay;
use overlay_components::draw_sam_mask_preview;
use overlay_components::sam_mask_svg_path;
use overlay_components::sam_mask_value_at;
use view::overlay_components;

use features::measurements::gating_state::{
    gateable_columns, object_point_matches_gate, point_in_polygon as ui_point_in_polygon,
};
use features::measurements::gating_view as gating_volume_components;
use gating_volume_components::axis_slider;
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

use metadata_components::metadata_property_text;
use metadata_components::BulkMetadataEditor;
use metadata_components::ImageMetadataEditor;
use view::metadata_components;

use channel_components::ChannelColorPicker;
use channel_components::ChannelRow;
use channel_components::ContrastRange;
use view::channel_components;
