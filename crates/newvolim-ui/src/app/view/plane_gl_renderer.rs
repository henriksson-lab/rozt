//! Typed Rust ownership of one retained WebGL2 plane surface.

use super::plane_gl_overlay::{OverlayDrawStats, PlaneOverlayGpu, PlaneOverlayPrograms};
use super::plane_gl_warp::{self as warp_gl, ResidentField, ResidentVolume, WarpPrograms};
use super::plane_overlay_scene::{OverlayChannel, PlaneOverlayScene};
use crate::app::services::raw_plane_pipeline::{
    RawLabelPresentation, RawLabelPresentationKey, RawPlaneSceneTag, RawPlaneTile, RawTextureKey,
    RawTextureValues, RawWarpSpec,
};
use crate::workspace_presentation::{
    PaneContent, PaneId, PaneSurface, PaneSurfaceBackend, PaneSurfaceRect, WorkspaceSurfaceLayout,
};
use js_sys::{Array, Float32Array, Int32Array, Object, Uint16Array, Uint32Array, Uint8Array};
use leptos::prelude::*;
use newvolim_protocol::SourceChunkValues;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};

/// Fast non-cryptographic hasher (Fx: rotate, xor, multiply) for texture-key maps. Their keys
/// are internal and carry strings; a scene install re-hashes every tile key on every knot move,
/// where SipHash dominated the frame.
#[derive(Clone, Copy, Default)]
struct FxBuild;

struct FxHasher(u64);

impl std::hash::BuildHasher for FxBuild {
    type Hasher = FxHasher;
    fn build_hasher(&self) -> FxHasher {
        FxHasher(0)
    }
}

impl std::hash::Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes(chunk.try_into().expect("eight bytes"));
            self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(SEED);
        }
        for byte in chunks.remainder() {
            self.0 = (self.0.rotate_left(5) ^ u64::from(*byte)).wrapping_mul(SEED);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type KeyMap<V> = HashMap<RawTextureKey, V, FxBuild>;
type KeySet = HashSet<RawTextureKey, FxBuild>;
use std::rc::{Rc, Weak};
use wasm_bindgen::{closure::Closure, JsCast, JsValue};
use web_sys::{
    Element, HtmlCanvasElement, ResizeObserver, WebGl2RenderingContext as Gl, WebGlBuffer,
    WebGlProgram, WebGlQuery, WebGlShader, WebGlSync, WebGlTexture, WebGlUniformLocation,
    WebGlVertexArrayObject,
};

const MAX_TEXTURE_ARRAY_BANK_BYTES: usize = 16 * 1024 * 1024;
const MAX_TELEMETRY_FRAMES: usize = 240;
const MAX_UPLOAD_BYTES_PER_FRAME: usize = 8 * 1024 * 1024;
const MAX_UPLOAD_ITEMS_PER_FRAME: usize = 16;
const MAX_INSTANCES_PER_DRAW: usize = 128;
/// Minimum GPU allowance for the scenes on screen. The cache budget is a heuristic from
/// `navigator.deviceMemory` (absent in Firefox: 128 MiB); views with many displaced instances need
/// several hundred MiB of 3D warp textures to draw at all. Real exhaustion still lowers the budget
/// through context loss; beyond the ceiling, tiles are skipped rather than failing the frame.
/// Whether displaced layers use the per-pane displacement pre-pass unless overridden.
const WARP_PREPASS_DEFAULT: bool = false;
const VISIBLE_SCENE_FLOOR_BYTES: usize = 1536 * 1024 * 1024;

const VERTEX_SHADER: &str = r#"#version 300 es
precision highp float;
uniform mat3x2 cameraFrame; uniform vec2 viewport;
layout(location=0) in vec2 worldOrigin; layout(location=1) in vec2 worldU;
layout(location=2) in vec2 worldV; layout(location=3) in vec4 instanceUvRect;
layout(location=4) in float instanceTextureLayer;
const vec2 points[4] = vec2[4](vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(1.,1.));
out vec2 uv; flat out int textureLayer;
void main() { vec2 p=points[gl_VertexID]; uv=mix(instanceUvRect.xy,instanceUvRect.zw,p);
  textureLayer=int(instanceTextureLayer+.5);
  vec2 origin=cameraFrame[0]+cameraFrame[1]*worldOrigin.x+cameraFrame[2]*worldOrigin.y;
  vec2 u=cameraFrame[1]*worldU.x+cameraFrame[2]*worldU.y;
  vec2 v=cameraFrame[1]*worldV.x+cameraFrame[2]*worldV.y;
  vec2 pixel=origin+u*p.x+v*p.y;
  gl_Position=vec4(pixel.x/viewport.x*2.-1.,1.-pixel.y/viewport.y*2.,0.,1.); }
"#;

// Selected layers (`highlight`) get a two-pixel outline just outside their displayed tissue:
// four extra taps one screen-space step away, only for highlighted batches.
const FLOAT_SHADER: &str = r#"#version 300 es
precision highp float; precision highp sampler2DArray; uniform sampler2DArray source; uniform vec2 windowRange;
uniform vec3 channelColor; uniform float opacity; uniform bool inverted; uniform bool highlight;
in vec2 uv; flat in int textureLayer; out vec4 outputColor;
float tissue(vec2 at){ float raw=texture(source,vec3(at,float(textureLayer))).r; if(isnan(raw)||isinf(raw))return 0.;
 return (raw-windowRange.x)/max(abs(windowRange.y-windowRange.x),1e-20); }
void main(){ vec2 dx=dFdx(uv)*2.; vec2 dy=dFdy(uv)*2.;
 float raw=texture(source,vec3(uv,float(textureLayer))).r; if(isnan(raw)||isinf(raw))discard; float span=max(abs(windowRange.y-windowRange.x),1e-20);
 float value=clamp((raw-windowRange.x)/span,0.,1.);
 if(highlight&&(raw-windowRange.x)/span<=.1){ float near=max(max(tissue(uv+dx),tissue(uv-dx)),max(tissue(uv+dy),tissue(uv-dy)));
  if(near>.1){outputColor=vec4(1.,.31,.85,1.);return;} }
 if(inverted)value=1.-value;
 float alpha=value*opacity; outputColor=vec4(channelColor*alpha,alpha); }
"#;

const UINT_SHADER: &str = r#"#version 300 es
precision highp float; precision highp usampler2DArray; uniform usampler2DArray source;
uniform vec2 windowRange; uniform vec3 channelColor; uniform float opacity; uniform bool inverted; uniform bool highlight;
in vec2 uv; flat in int textureLayer; out vec4 outputColor;
float tissue(vec2 at){ float raw=float(texture(source,vec3(at,float(textureLayer))).r);
 return (raw-windowRange.x)/max(abs(windowRange.y-windowRange.x),1e-20); }
void main(){ vec2 dx=dFdx(uv)*2.; vec2 dy=dFdy(uv)*2.;
 float raw=float(texture(source,vec3(uv,float(textureLayer))).r); float span=max(abs(windowRange.y-windowRange.x),1e-20);
 float value=clamp((raw-windowRange.x)/span,0.,1.);
 if(highlight&&(raw-windowRange.x)/span<=.1){ float near=max(max(tissue(uv+dx),tissue(uv-dx)),max(tissue(uv+dy),tissue(uv-dy)));
  if(near>.1){outputColor=vec4(1.,.31,.85,1.);return;} }
 if(inverted)value=1.-value;
 float alpha=value*opacity; outputColor=vec4(channelColor*alpha,alpha); }
"#;

const LABEL_SHADER: &str = r#"#version 300 es
precision highp float; precision highp usampler2DArray; uniform usampler2DArray source;
uniform highp usampler2D labelPresentation; uniform ivec2 presentationSize;
uniform int presentationCount; uniform bool isolate; uniform float opacity; uniform bool outline;
in vec2 uv; flat in int textureLayer; out vec4 outputColor;
bool sameId(uvec2 a,uvec2 b){return all(equal(a,b));}
bool lessId(uvec2 a,uvec2 b){return a.y<b.y||(a.y==b.y&&a.x<b.x);}
uint presentationFlags(uvec2 id){int lo=0;int hi=presentationCount;
 for(int step=0;step<32;step++){if(lo>=hi)break;int mid=lo+(hi-lo)/2;
  ivec2 at=ivec2(mid%presentationSize.x,mid/presentationSize.x);
  uvec4 item=texelFetch(labelPresentation,at,0);uvec2 found=item.xy;
  if(sameId(found,id))return item.z;if(lessId(found,id))lo=mid+1;else hi=mid;}
 return 0u;}
vec3 identityColor(uvec2 id){uint h=id.x^(id.y*2246822519u); h^=h>>16;h*=2246822519u;
 h^=h>>13;h*=3266489917u;h^=h>>16;
 return vec3(float((h>>0)&255u),float((h>>8)&255u),float((h>>16)&255u))/255.*.72+.28;}
void main(){ivec3 size=textureSize(source,0);ivec2 at=clamp(ivec2(uv*vec2(size.xy)),ivec2(0),size.xy-1);
 uvec4 value=texelFetch(source,ivec3(at,textureLayer),0);uvec2 id=value.xy;if(id.x==0u&&id.y==0u)discard;
 bool boundary=false;bool thick=false;for(int y=-2;y<=2;y++)for(int x=-2;x<=2;x++){
  if(x==0&&y==0)continue;uvec2 other=texelFetch(source,ivec3(clamp(at+ivec2(x,y),ivec2(0),size.xy-1),textureLayer),0).xy;
  bool different=!sameId(id,other);thick=thick||different;if(abs(x)<=1&&abs(y)<=1)boundary=boundary||different;}
 uint flags=presentationFlags(id);bool selected=(flags&1u)!=0u;bool hovered=(flags&2u)!=0u;
 if(isolate&&!selected)discard;
 vec3 color=selected&&thick?vec3(1.):hovered&&boundary?vec3(1.,.85,.15):identityColor(id);
 float alpha=(outline&&!boundary&&!selected)?0.0:opacity;outputColor=vec4(color*alpha,alpha);}
"#;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum TextureKind {
    Float,
    Uint,
    Label,
}

#[derive(Clone)]
struct RetainedTile {
    key: RawTextureKey,
    layer_id: u64,
    kind: TextureKind,
    array_class: TextureArrayClass,
    world_frame: [f64; 6],
    screen_frame: [f32; 6],
    window: [f32; 2],
    color: [f32; 3],
    opacity: f32,
    inverted: bool,
    uv_rect: [f32; 4],
    outline: bool,
    label_presentation: Option<RawLabelPresentationKey>,
    warp: Option<std::sync::Arc<RawWarpSpec>>,
}

impl From<&RawPlaneTile> for RetainedTile {
    fn from(tile: &RawPlaneTile) -> Self {
        let kind = match &tile.values {
            RawTextureValues::Source(values) => match values.as_ref() {
                SourceChunkValues::F32(_) => TextureKind::Float,
                _ => TextureKind::Uint,
            },
            RawTextureValues::Label(_) => TextureKind::Label,
        };
        Self {
            key: tile.key.clone(),
            layer_id: tile.layer_id,
            kind,
            array_class: texture_array_class(tile),
            world_frame: tile.world_frame,
            screen_frame: tile.screen_frame,
            window: tile.window,
            color: tile.color,
            opacity: tile.opacity,
            inverted: tile.inverted,
            uv_rect: tile.uv_rect,
            outline: tile.outline,
            label_presentation: tile
                .label_presentation
                .as_ref()
                .map(|presentation| presentation.key.clone()),
            warp: tile.warp.clone(),
        }
    }
}

impl RetainedTile {
    fn same_resource_geometry(&self, other: &Self) -> bool {
        self.key == other.key
            && self.kind == other.kind
            && self.array_class == other.array_class
            && self.world_frame == other.world_frame
            && self.uv_rect == other.uv_rect
    }

    fn apply_display(&mut self, other: Self) {
        self.screen_frame = other.screen_frame;
        self.window = other.window;
        self.color = other.color;
        self.opacity = other.opacity;
        self.inverted = other.inverted;
        self.outline = other.outline;
        self.label_presentation = other.label_presentation;
        self.warp = other.warp;
    }
}

struct Program {
    value: WebGlProgram,
    camera_frame: Option<WebGlUniformLocation>,
    viewport: Option<WebGlUniformLocation>,
    window_range: Option<WebGlUniformLocation>,
    channel_color: Option<WebGlUniformLocation>,
    opacity: Option<WebGlUniformLocation>,
    inverted: Option<WebGlUniformLocation>,
    highlight: Option<WebGlUniformLocation>,
    outline: Option<WebGlUniformLocation>,
    label_presentation: Option<WebGlUniformLocation>,
    presentation_size: Option<WebGlUniformLocation>,
    presentation_count: Option<WebGlUniformLocation>,
    isolate: Option<WebGlUniformLocation>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum TextureStorageKind {
    U8,
    U16,
    U32,
    F32,
    Label,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TextureArrayClass {
    kind: TextureStorageKind,
    width: u32,
    height: u32,
}

struct TextureArrayBank {
    value: WebGlTexture,
    class: TextureArrayClass,
    free_layers: Vec<u32>,
    live_layers: usize,
    bytes: usize,
}

struct ResidentTexture {
    bank: u64,
    layer: u32,
    uv_scale: [f32; 2],
    used: u64,
}

struct ResidentLabelPresentation {
    value: WebGlTexture,
    size: [i32; 2],
    count: i32,
    isolate: bool,
    bytes: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FrameTelemetry {
    gap_ms: Option<f64>,
    submit_cpu_ms: f64,
    layout_cpu_ms: f64,
    upload_cpu_ms: f64,
    input_to_present_ms: Option<f64>,
    width: u32,
    height: u32,
    tiles: usize,
    textures: usize,
    texture_bytes: usize,
    label_presentation_bytes: usize,
    overlay_bytes: usize,
    gpu_bytes: usize,
    full_redraw: bool,
    redrawn_panes: Vec<RedrawnPaneTelemetry>,
    presented_scenes: Vec<PresentedSceneTelemetry>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RedrawnPaneTelemetry {
    pane: String,
    tiles: usize,
    batches: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PresentedSceneTelemetry {
    pane: String,
    semantic: RawPlaneSceneTag,
    /// Pane-world (reference voxel) to pane backing-pixel affine `[o, u, v]` and the pane's
    /// backing rectangle `[left, top, width, height]`: the exact scientific camera, so browser
    /// oracles can compute an independent reference image.
    camera: Option<[f32; 6]>,
    rect: [i32; 4],
    warp_tiles: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextTelemetry {
    vendor: String,
    renderer: String,
    unmasked_vendor: Option<String>,
    unmasked_renderer: Option<String>,
    max_viewport_dims: [u32; 2],
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct RendererTelemetry {
    contexts_created: u64,
    contexts_lost: u64,
    draws: u64,
    tiles_submitted: u64,
    instanced_draw_calls: u64,
    instances_submitted: u64,
    max_instances_per_draw: usize,
    texture_hits: u64,
    texture_misses: u64,
    texture_uploads: u64,
    upload_bytes: u64,
    evictions: u64,
    resource_reuploads: u64,
    explained_resource_reuploads: u64,
    unexplained_resource_reuploads: u64,
    resizes: u64,
    upload_budget_yields: u64,
    /// Tiles that could not be admitted to the GPU and were skipped (not drawn).
    skipped_uploads: u64,
    scene_installs: u64,
    /// Scenes staged behind the current front until their textures were resident.
    staged_scene_installs: u64,
    display_updates: u64,
    camera_updates: u64,
    layout_revision: u64,
    layout_panes: usize,
    layout_webgl2_panes: usize,
    layout_volume_panes: usize,
    gpu_disjoint_samples: u64,
    outstanding_upload_bytes: u64,
    overlay_scene_installs: u64,
    overlay_upload_bytes: u64,
    overlay_draw_calls: u64,
    overlay_primitives: u64,
    overlay_points: u64,
    overlay_segments: u64,
    /// Legacy Canvas2D overlays cleared pane-sized buffers. Retained WebGL overlays have no such
    /// operation; keeping the counter explicit makes that invariant browser-auditable.
    overlay_full_pane_clears: u64,
    warp_volume_uploads: u64,
    warp_field_uploads: u64,
    warp_draw_calls: u64,
    warp_prepass_draws: u64,
    gpu_bytes_high_water: usize,
    gpu_budget_bytes: usize,
    gpu_pressure_events: u64,
    contexts: VecDeque<ContextTelemetry>,
    frames: VecDeque<FrameTelemetry>,
    gpu_samples_ms: VecDeque<f64>,
    upload_fence_samples_ms: VecDeque<f64>,
}

thread_local! {
    static TELEMETRY: RefCell<RendererTelemetry> = RefCell::new(RendererTelemetry::default());
    static LAYER_PREVIEW: RefCell<Option<LayerPreview>> = const { RefCell::new(None) };
    static LAYER_PREVIEW_GENERATION: Cell<u64> = const { Cell::new(0) };
    static SCENE_INSTALL_SEQ: Cell<u64> = const { Cell::new(0) };
    static SELECTED_LAYERS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static SELECTED_GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Image layers drawn with the selection outline. Only a change redraws the panes (no scene
/// or draw-plan rebuild); drawing looks the layer up once per style batch.
pub(in crate::app) fn set_selected_layers(layer_ids: Vec<u64>) {
    let changed = SELECTED_LAYERS.with(|selected| {
        let mut selected = selected.borrow_mut();
        if *selected == layer_ids {
            false
        } else {
            *selected = layer_ids;
            true
        }
    });
    if changed {
        SELECTED_GENERATION.with(|value| value.set(value.get().wrapping_add(1)));
    }
}

/// How one pane orientation shows a layer whose pose is being dragged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum PlanePreview {
    /// The pose change keeps the pane's plane (e.g. a z rotation or an in-plane move in XY):
    /// the resident tiles are exact after this 2D affine of pane coordinates,
    /// `[h, v] -> [a*h + b*v + e, c*h + d*v + f]` for `[a, b, c, d, e, f]`.
    Exact([f64; 6]),
    /// The slice through the layer changes: its last tiles are shown dimmed until release.
    Stale,
}

/// Live pose preview of one image layer: its resident tiles are re-placed (or dimmed) on the
/// GPU, with no refetch, reslice or scene rebuild. After release it keeps applying to a pane
/// until that pane installs a scene built with the committed pose.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct LayerPreview {
    /// The layers moved together by the same world transform.
    pub(in crate::app) layer_ids: Vec<u64>,
    /// For XY, XZ and YZ panes.
    pub(in crate::app) planes: [PlanePreview; 3],
    pub(in crate::app) release_seq: Option<u64>,
    pub(in crate::app) released_at: Option<f64>,
}

pub(in crate::app) fn set_layer_preview(preview: Option<LayerPreview>) {
    LAYER_PREVIEW.with(|value| *value.borrow_mut() = preview);
    LAYER_PREVIEW_GENERATION.with(|value| value.set(value.get().wrapping_add(1)));
}

/// The drag ended: keep the preview on each pane only until it installs a newer scene.
pub(in crate::app) fn release_layer_preview() {
    if let Some(mut preview) = LAYER_PREVIEW.with(|value| value.borrow().clone()) {
        preview.release_seq = Some(SCENE_INSTALL_SEQ.with(Cell::get));
        preview.released_at = Some(now());
        set_layer_preview(Some(preview));
    }
}

fn next_install_seq() -> u64 {
    SCENE_INSTALL_SEQ.with(|value| {
        let next = value.get().wrapping_add(1);
        value.set(next);
        next
    })
}

/// Opacity factor of a layer's tiles in a pane under the live preview (dimmed when stale).
fn preview_opacity(pane: &PaneRenderState, layer_id: u64) -> f32 {
    let Some(preview) = LAYER_PREVIEW.with(|value| value.borrow().clone()) else {
        return 1.0;
    };
    if !preview.layer_ids.contains(&layer_id) || preview.release_seq.is_some_and(|seq| pane.install_seq > seq) {
        return 1.0;
    }
    let index = match pane.semantic.plane.as_str() {
        "xy" => 0,
        "xz" => 1,
        "yz" => 2,
        _ => return 1.0,
    };
    if preview.planes[index] == PlanePreview::Stale { 0.35 } else { 1.0 }
}

/// The pane's scene with the live preview applied, if one applies to it.
fn previewed_scene<'a>(pane: &'a PaneRenderState) -> std::borrow::Cow<'a, [RetainedTile]> {
    let Some(preview) = LAYER_PREVIEW.with(|value| value.borrow().clone()) else {
        return std::borrow::Cow::Borrowed(&pane.scene);
    };
    if preview.release_seq.is_some_and(|seq| pane.install_seq > seq) {
        return std::borrow::Cow::Borrowed(&pane.scene);
    }
    let index = match pane.semantic.plane.as_str() {
        "xy" => 0,
        "xz" => 1,
        "yz" => 2,
        _ => return std::borrow::Cow::Borrowed(&pane.scene),
    };
    if !pane.scene.iter().any(|tile| preview.layer_ids.contains(&tile.layer_id) && tile.warp.is_none()) {
        return std::borrow::Cow::Borrowed(&pane.scene);
    }
    let mut scene = pane.scene.clone();
    for tile in scene.iter_mut().filter(|tile| preview.layer_ids.contains(&tile.layer_id) && tile.warp.is_none()) {
        match preview.planes[index] {
            PlanePreview::Exact([a, b, c, d, e, f]) => {
                let [ox, oy, ux, uy, vx, vy] = tile.world_frame;
                tile.world_frame = [
                    a * ox + b * oy + e,
                    c * ox + d * oy + f,
                    a * ux + b * uy,
                    c * ux + d * uy,
                    a * vx + b * vy,
                    c * vx + d * vy,
                ];
            }
            // Dimmed through `preview_opacity` (opacity is a per-batch uniform).
            PlanePreview::Stale => {}
        }
    }
    std::borrow::Cow::Owned(scene)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum PlaneSurfaceKey {
    Pane(PaneId),
    Ephemeral(u64),
}

impl PlaneSurfaceKey {
    fn diagnostic_name(self) -> String {
        match self {
            Self::Pane(id) => format!("pane:{}", id.0),
            Self::Ephemeral(id) => format!("ephemeral:{id}"),
        }
    }
}

struct LayoutAnchor {
    token: u64,
    content: PaneContent,
    backend: PaneSurfaceBackend,
    element: Element,
}

struct SurfaceAnchor {
    token: u64,
    content: PaneContent,
    element: Element,
}

pub(super) fn diagnostics_json() -> Result<String, String> {
    TELEMETRY.with(|telemetry| {
        serde_json::to_string(&*telemetry.borrow())
            .map_err(|error| format!("renderer diagnostics could not be serialized: {error}"))
    })
}

struct MountedCanvas {
    canvas: HtmlCanvasElement,
    context_lost: Closure<dyn FnMut(web_sys::Event)>,
    context_restored: Closure<dyn FnMut(web_sys::Event)>,
    window_resize: Closure<dyn FnMut(web_sys::Event)>,
    resize_observer: ResizeObserver,
    _resize_observer_callback: Closure<dyn FnMut(Array, ResizeObserver)>,
}

#[derive(Clone)]
struct RetainedPaneInput {
    /// The surface token that installed this input (see `PlaneGlSurface::install_scene`).
    owner: u64,
    extent: [u32; 2],
    tiles: Vec<RawPlaneTile>,
    camera: Option<[f32; 6]>,
    semantic: RawPlaneSceneTag,
}

struct WorkspaceGlState {
    mounted: Option<MountedCanvas>,
    renderer: Option<PlaneGlRenderer>,
    frame_scheduled: bool,
    /// A browser context-restoration event has occurred but the first replacement context has
    /// not yet been constructed successfully. Some ANGLE implementations dispatch `restored`
    /// one animation frame before `getContext` is usable; retry only this bounded lifecycle state
    /// instead of leaving a scientifically blank canvas or spinning after unrelated failures.
    context_recovery_pending: bool,
    context_lost: bool,
    layout_anchors: HashMap<PaneId, LayoutAnchor>,
    surface_anchors: HashMap<PlaneSurfaceKey, SurfaceAnchor>,
    retained: HashMap<PlaneSurfaceKey, RetainedPaneInput>,
    /// Retained overlay scenes per pane and channel (objects, deform tools, ...).
    overlays: HashMap<(PaneId, OverlayChannel), PlaneOverlayScene>,
    cpu_tiles: KeyMap<RawPlaneTile>,
    pending_input_at: Option<f64>,
    published_layout: Option<WorkspaceSurfaceLayout>,
    renderer_layouts: Vec<(PlaneSurfaceKey, [i32; 4])>,
    layout_extent: [u32; 2],
    layout_dirty: bool,
    layout_revision: u64,
}

/// One GPU authority for every compatible 2D pane in a viewer workspace. Pane components retain
/// only typed handles and DOM anchors; this object alone owns the WebGL context and texture cache.
#[derive(Clone)]
pub(in crate::app) struct PlaneGlWorkspace {
    state: Rc<RefCell<WorkspaceGlState>>,
    next_surface: Rc<Cell<u64>>,
    layout: RwSignal<Option<WorkspaceSurfaceLayout>, LocalStorage>,
}

impl PlaneGlWorkspace {
    /// Stamp an input that changes what the panes show (e.g. a knot drag) for the
    /// input-to-present telemetry, as camera changes do.
    /// Redraw on the next animation frame (e.g. after a live layer preview change).
    pub(in crate::app) fn request_frame(&self) {
        self.schedule_frame();
    }

    pub(crate) fn note_input(&self) {
        self.state.borrow_mut().pending_input_at.get_or_insert_with(now);
    }

    pub(in crate::app) fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(WorkspaceGlState {
                mounted: None,
                renderer: None,
                frame_scheduled: false,
                context_recovery_pending: false,
                context_lost: false,
                layout_anchors: HashMap::new(),
                surface_anchors: HashMap::new(),
                retained: HashMap::new(),
                overlays: HashMap::new(),
                cpu_tiles: KeyMap::default(),
                pending_input_at: None,
                published_layout: None,
                renderer_layouts: Vec::new(),
                layout_extent: [1, 1],
                layout_dirty: true,
                layout_revision: 0,
            })),
            next_surface: Rc::new(Cell::new(1)),
            layout: RwSignal::new_local(None),
        }
    }

    pub(super) fn attach_canvas(&self, canvas: HtmlCanvasElement) {
        let weak = Rc::downgrade(&self.state);
        let context_lost = Closure::wrap(Box::new(move |event: web_sys::Event| {
            event.prevent_default();
            let reduced_budget = crate::client_cache_budget::report_gpu_pressure();
            if let Some(state) = weak.upgrade() {
                let mut state = state.borrow_mut();
                state.renderer = None;
                state.context_recovery_pending = true;
                state.context_lost = true;
            }
            TELEMETRY.with(|value| {
                let mut value = value.borrow_mut();
                value.contexts_lost += 1;
                value.gpu_pressure_events += 1;
                value.gpu_budget_bytes = reduced_budget;
            });
        }) as Box<dyn FnMut(_)>);
        canvas
            .add_event_listener_with_callback(
                "webglcontextlost",
                context_lost.as_ref().unchecked_ref(),
            )
            .expect("canvas accepts WebGL context-loss listener");
        let workspace = self.clone();
        let context_restored = Closure::wrap(Box::new(move |_event: web_sys::Event| {
            let mut state = workspace.state.borrow_mut();
            state.renderer = None;
            state.context_recovery_pending = true;
            state.context_lost = false;
            drop(state);
            workspace.schedule_frame();
        }) as Box<dyn FnMut(_)>);
        canvas
            .add_event_listener_with_callback(
                "webglcontextrestored",
                context_restored.as_ref().unchecked_ref(),
            )
            .expect("canvas accepts WebGL context-restored listener");
        let workspace = self.clone();
        let window_resize = Closure::wrap(Box::new(move |_event: web_sys::Event| {
            workspace.state.borrow_mut().layout_dirty = true;
            workspace.schedule_frame();
        }) as Box<dyn FnMut(_)>);
        if let Some(window) = web_sys::window() {
            let _ = window
                .add_event_listener_with_callback("resize", window_resize.as_ref().unchecked_ref());
        }
        let weak_state: Weak<RefCell<WorkspaceGlState>> = Rc::downgrade(&self.state);
        let weak_next = Rc::downgrade(&self.next_surface);
        let layout = self.layout;
        let resize_observer_callback =
            Closure::wrap(Box::new(move |_entries: Array, _observer: ResizeObserver| {
                let (Some(state), Some(next_surface)) = (weak_state.upgrade(), weak_next.upgrade())
                else {
                    return;
                };
                state.borrow_mut().layout_dirty = true;
                PlaneGlWorkspace {
                    state,
                    next_surface,
                    layout,
                }
                .schedule_frame();
            }) as Box<dyn FnMut(_, _)>);
        let resize_observer =
            ResizeObserver::new(resize_observer_callback.as_ref().unchecked_ref())
                .expect("browser provides ResizeObserver for retained pane layout");
        let mut state = self.state.borrow_mut();
        state.renderer = None;
        state.layout_dirty = true;
        state.mounted = Some(MountedCanvas {
            canvas,
            context_lost,
            context_restored,
            window_resize,
            resize_observer,
            _resize_observer_callback: resize_observer_callback,
        });
        drop(state);
        self.refresh_resize_observer();
        self.schedule_frame();
    }

    pub(super) fn detach_canvas(&self) {
        let mut state = self.state.borrow_mut();
        if let Some(mounted) = state.mounted.take() {
            mounted.resize_observer.disconnect();
            let _ = mounted.canvas.remove_event_listener_with_callback(
                "webglcontextlost",
                mounted.context_lost.as_ref().unchecked_ref(),
            );
            let _ = mounted.canvas.remove_event_listener_with_callback(
                "webglcontextrestored",
                mounted.context_restored.as_ref().unchecked_ref(),
            );
            if let Some(window) = web_sys::window() {
                let _ = window.remove_event_listener_with_callback(
                    "resize",
                    mounted.window_resize.as_ref().unchecked_ref(),
                );
            }
        }
        state.renderer = None;
        state.frame_scheduled = false;
        state.context_recovery_pending = false;
    }

    fn refresh_resize_observer(&self) {
        let mut state = self.state.borrow_mut();
        state.layout_dirty = true;
        let Some(mounted) = state.mounted.as_ref() else {
            return;
        };
        mounted.resize_observer.disconnect();
        mounted.resize_observer.observe(&mounted.canvas);
        for anchor in state.layout_anchors.values() {
            mounted.resize_observer.observe(&anchor.element);
        }
        for anchor in state.surface_anchors.values() {
            mounted.resize_observer.observe(&anchor.element);
        }
    }

    fn allocate_surface(
        &self,
        pane_id: Option<PaneId>,
        content: PaneContent,
        anchor: Element,
    ) -> PlaneGlSurface {
        let token = self.next_surface.get();
        self.next_surface.set(token.wrapping_add(1).max(1));
        let id = pane_id.map_or(PlaneSurfaceKey::Ephemeral(token), PlaneSurfaceKey::Pane);
        self.state.borrow_mut().surface_anchors.insert(
            id,
            SurfaceAnchor {
                token,
                content,
                element: anchor,
            },
        );
        self.refresh_resize_observer();
        self.schedule_frame();
        PlaneGlSurface {
            workspace: self.clone(),
            id,
            token,
        }
    }

    pub(super) fn register_pane_anchor(
        &self,
        pane_id: PaneId,
        content: PaneContent,
        backend: PaneSurfaceBackend,
        element: Element,
    ) -> PlaneLayoutRegistration {
        let token = self.next_surface.get();
        self.next_surface.set(token.wrapping_add(1).max(1));
        self.state.borrow_mut().layout_anchors.insert(
            pane_id,
            LayoutAnchor {
                token,
                content,
                backend,
                element,
            },
        );
        self.refresh_resize_observer();
        self.schedule_frame();
        PlaneLayoutRegistration {
            workspace: self.clone(),
            pane_id,
            token,
        }
    }

    /// Last atomically published pane/backend/rectangle snapshot. Overlay and volume producers can
    /// use this by `PaneId`; they never need to infer compositor coordinates independently.
    pub(in crate::app) fn layout_snapshot(&self) -> Option<WorkspaceSurfaceLayout> {
        self.layout.get_untracked()
    }

    pub(in crate::app) fn layout_signal(
        &self,
    ) -> ReadSignal<Option<WorkspaceSurfaceLayout>, LocalStorage> {
        self.layout.read_only()
    }

    /// Replace the semantic object/track scene for one pane. The scene is camera-independent and
    /// remains in CPU authority for context recovery; pan and zoom never call this method.
    pub(in crate::app) fn set_overlay(&self, pane_id: PaneId, scene: Option<PlaneOverlayScene>) {
        self.set_overlay_channel(pane_id, OverlayChannel::Objects, scene);
    }

    /// Replace one overlay channel of a pane (the instanced overlay layer shared by every
    /// interactive overlay). Scenes are in pane voxel coordinates; pan and zoom only change the
    /// camera uniforms, so producers call this when their content changes, never per frame.
    pub(in crate::app) fn set_overlay_channel(
        &self,
        pane_id: PaneId,
        channel: OverlayChannel,
        scene: Option<PlaneOverlayScene>,
    ) {
        let result = {
            let mut state = self.state.borrow_mut();
            match scene {
                Some(scene) if !scene.is_empty() => {
                    state.overlays.insert((pane_id, channel), scene);
                }
                _ => {
                    state.overlays.remove(&(pane_id, channel));
                }
            }
            let scene = state.overlays.get(&(pane_id, channel)).cloned();
            state
                .renderer
                .as_mut()
                .map(|renderer| {
                    renderer.set_overlay(PlaneSurfaceKey::Pane(pane_id), channel, scene.as_ref())
                })
                .transpose()
        };
        if let Err(message) = result {
            web_sys::console::error_1(&JsValue::from_str(&message));
        }
        self.schedule_frame();
    }

    /// Context loss suspends GPU submission, while CPU scenes and camera state stay current.
    /// Do not turn a recoverable browser lifecycle event into a terminal pane-load failure.
    fn context_is_lost(&self) -> bool {
        let state = self.state.borrow();
        state.context_lost
            || state
                .renderer
                .as_ref()
                .is_some_and(|renderer| renderer.gl.is_context_lost())
    }

    fn scene_submission_deferred(&self) -> bool {
        let state = self.state.borrow();
        state.context_lost
            || (state.context_recovery_pending && state.renderer.is_none())
            || state
                .renderer
                .as_ref()
                .is_some_and(|renderer| renderer.gl.is_context_lost())
    }

    fn with_renderer<T>(
        &self,
        operation: impl FnOnce(&mut PlaneGlRenderer) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut state = self.state.borrow_mut();
        if state
            .renderer
            .as_ref()
            .is_some_and(|renderer| renderer.gl.is_context_lost())
        {
            state.renderer = None;
            TELEMETRY.with(|value| value.borrow_mut().contexts_lost += 1);
        }
        if state.renderer.is_none() {
            let canvas = state
                .mounted
                .as_ref()
                .map(|mounted| mounted.canvas.clone())
                .ok_or_else(|| "workspace WebGL canvas is not mounted".to_owned())?;
            let mut renderer = PlaneGlRenderer::new(&canvas)?;
            // A replacement WebGL context has no viewport/layout state. Scene replay alone is
            // insufficient because newly installed panes begin with zero-sized rectangles.
            // Force the normal atomic layout path in this same frame before drawing recovered
            // scientific pixels.
            state.layout_dirty = true;
            for (surface, retained) in &state.retained {
                let recovered = retained
                    .tiles
                    .iter()
                    .map(|tile| {
                        if matches!(tile.values, RawTextureValues::Label(None)) {
                            let mut recovered = tile.clone();
                            if let Some(scientific) = state.cpu_tiles.get(&tile.key) {
                                // Context recovery needs immutable IDs, while the current retained
                                // tile remains authoritative for selection/hover/isolate styling.
                                recovered.values = scientific.values.clone();
                            }
                            recovered
                        } else {
                            tile.clone()
                        }
                    })
                    .collect::<Vec<_>>();
                renderer.install_scene(
                    *surface,
                    retained.extent,
                    &recovered,
                    &retained.semantic,
                    true,
                    false,
                )?;
                if let Some(camera) = retained.camera {
                    renderer.camera(*surface, retained.extent, camera)?;
                }
            }
            for ((pane_id, channel), scene) in &state.overlays {
                renderer.set_overlay(PlaneSurfaceKey::Pane(*pane_id), *channel, Some(scene))?;
            }
            state.renderer = Some(renderer);
        }
        operation(state.renderer.as_mut().expect("renderer initialized"))
    }

    fn schedule_frame(&self) {
        let should_schedule = {
            let mut state = self.state.borrow_mut();
            if state.frame_scheduled {
                false
            } else {
                state.frame_scheduled = true;
                true
            }
        };
        if !should_schedule {
            return;
        }
        let workspace = self.clone();
        let callback = Closure::once_into_js(move || workspace.run_frame());
        let requested = web_sys::window().and_then(|window| {
            window
                .request_animation_frame(callback.unchecked_ref())
                .ok()
        });
        if requested.is_none() {
            self.state.borrow_mut().frame_scheduled = false;
        }
    }

    fn run_frame(&self) {
        let frame_started = now();
        // Consume the RAF admission before touching WebGL. A callback can run while the context is
        // lost; if renderer reconstruction then fails while `frame_scheduled` stays true, the
        // subsequent `webglcontextrestored` event cannot enqueue recovery and the canvas remains
        // blank forever. The browser still owns at most one callback: a restored event that arrives
        // before this callback simply lets this callback perform the reconstruction.
        self.state.borrow_mut().frame_scheduled = false;
        if self.context_is_lost() {
            return;
        }
        // A queued callback may outlive the page subtree which owned its canvas. Unmount is an
        // ordinary workspace lifecycle transition, not a renderer failure; retained CPU state is
        // replayed when attach_canvas schedules the next frame.
        if self.state.borrow().mounted.is_none() {
            return;
        }
        if let Err(message) = self.with_renderer(|_| Ok(())) {
            web_sys::console::error_1(&JsValue::from_str(&message));
            if self.state.borrow().context_recovery_pending {
                self.schedule_frame();
            }
            return;
        }
        let mut layout_to_publish = None;
        let continue_uploading = {
            let mut state = self.state.borrow_mut();
            let Some(mounted) = state.mounted.as_ref() else {
                return;
            };
            let canvas = mounted.canvas.clone();
            let canvas_rect = canvas.get_bounding_client_rect();
            // A workspace collapsed to no area (relayout during a window resize or tab restore)
            // has no layout to publish: keep the current one and its backing store, and measure
            // again once it has an extent, instead of reallocating a 1×1 drawing buffer and back.
            if state.layout_dirty && canvas_rect.width() >= 1.0 && canvas_rect.height() >= 1.0 {
                let dpr = web_sys::window()
                    .map_or(1.0, |window| window.device_pixel_ratio())
                    .max(1.0);
                let extent = [
                    (canvas_rect.width().max(1.0) * dpr).round() as u32,
                    (canvas_rect.height().max(1.0) * dpr).round() as u32,
                ];
                let mut measured_panes = state
                    .layout_anchors
                    .iter()
                    .map(|(pane_id, registered)| {
                        let element = state
                            .surface_anchors
                            .get(&PlaneSurfaceKey::Pane(*pane_id))
                            .map_or(&registered.element, |surface| &surface.element);
                        PaneSurface {
                            id: *pane_id,
                            content: registered.content,
                            backend: registered.backend,
                            rect: measured_surface_rect(element, &canvas_rect, dpr, extent),
                            z_order: u16::from(pane_id.0),
                        }
                    })
                    .collect::<Vec<_>>();
                measured_panes.extend(state.surface_anchors.iter().filter_map(
                    |(key, registered)| match key {
                        PlaneSurfaceKey::Pane(pane_id)
                            if !state.layout_anchors.contains_key(pane_id) =>
                        {
                            Some(PaneSurface {
                                id: *pane_id,
                                content: registered.content,
                                backend: PaneSurfaceBackend::SharedWebGl2dViewport,
                                rect: measured_surface_rect(
                                    &registered.element,
                                    &canvas_rect,
                                    dpr,
                                    extent,
                                ),
                                z_order: u16::from(pane_id.0),
                            })
                        }
                        _ => None,
                    },
                ));
                measured_panes.sort_by_key(|pane| pane.id.0);
                let next_revision = state.layout_revision.wrapping_add(1).max(1);
                let candidate =
                    WorkspaceSurfaceLayout::from_measured(next_revision, extent, measured_panes);
                if let Ok(candidate) = candidate {
                    if state
                        .published_layout
                        .as_ref()
                        .is_none_or(|published| !published.same_presentation(&candidate))
                    {
                        state.layout_revision = candidate.revision;
                        state.published_layout = Some(candidate.clone());
                        layout_to_publish = Some(candidate);
                        TELEMETRY.with(|telemetry| {
                            let mut telemetry = telemetry.borrow_mut();
                            let layout = state
                                .published_layout
                                .as_ref()
                                .expect("published layout was just stored");
                            telemetry.layout_revision = layout.revision;
                            telemetry.layout_panes = layout.panes.len();
                            telemetry.layout_webgl2_panes = layout
                                .panes
                                .iter()
                                .filter(|pane| {
                                    pane.backend == PaneSurfaceBackend::SharedWebGl2dViewport
                                })
                                .count();
                            telemetry.layout_volume_panes = layout
                                .panes
                                .iter()
                                .filter(|pane| {
                                    matches!(
                                        pane.backend,
                                        PaneSurfaceBackend::ServerVolumeFrame
                                            | PaneSurfaceBackend::BrowserWebGpuVolume
                                    )
                                })
                                .count();
                        });
                    }
                }
                let mut layouts = state
                    .published_layout
                    .as_ref()
                    .into_iter()
                    .flat_map(|layout| layout.panes.iter())
                    .filter(|pane| pane.backend == PaneSurfaceBackend::SharedWebGl2dViewport)
                    .map(|pane| {
                        (
                            PlaneSurfaceKey::Pane(pane.id),
                            surface_rect_array(pane.rect),
                        )
                    })
                    .collect::<Vec<_>>();
                let laid_out = layouts.iter().map(|(key, _)| *key).collect::<HashSet<_>>();
                layouts.extend(
                    state
                        .surface_anchors
                        .iter()
                        .filter_map(|(key, registered)| {
                            (!laid_out.contains(key)).then(|| {
                                let rect = measured_surface_rect(
                                    &registered.element,
                                    &canvas_rect,
                                    dpr,
                                    extent,
                                );
                                (*key, surface_rect_array(rect))
                            })
                        }),
                );
                state.renderer_layouts = layouts;
                state.layout_extent = extent;
                state.layout_dirty = false;
                if canvas.width() != extent[0] || canvas.height() != extent[1] {
                    canvas.set_width(extent[0]);
                    canvas.set_height(extent[1]);
                    TELEMETRY.with(|value| value.borrow_mut().resizes += 1);
                }
            }
            let extent = state.layout_extent;
            let input_at = state.pending_input_at.take();
            let recovering_context = state.context_recovery_pending;
            let WorkspaceGlState {
                renderer,
                renderer_layouts,
                ..
            } = &mut *state;
            let Some(renderer) = renderer.as_mut() else {
                return;
            };
            let layout_cpu_ms = now() - frame_started;
            let upload_started = now();
            let result = renderer.set_layout(extent, renderer_layouts).and_then(|_| {
                renderer.poll_gpu_telemetry();
                let uploaded_bytes = renderer.drain_uploads()?;
                renderer.track_upload_fence(uploaded_bytes);
                let upload_cpu_ms = now() - upload_started;
                renderer.render(
                    layout_cpu_ms,
                    upload_cpu_ms,
                    input_at.map(|started| now() - started),
                )
            });
            if let Err(message) = result {
                web_sys::console::error_1(&JsValue::from_str(&message));
                false
            } else {
                let continue_uploading = !renderer.pending_uploads.is_empty();
                if recovering_context && !continue_uploading {
                    // A restored WebGL framebuffer can already be readable through readPixels
                    // while Chromium still composites the pre-loss surface. Finish this one
                    // exceptional presentation and recreate the compositor attachment without
                    // resizing or replacing the scientific framebuffer. The follow-up full draw
                    // occurs after the canvas is visible again.
                    renderer.gl.finish();
                    state.context_recovery_pending = false;
                    let _ = canvas.set_attribute("style", "visibility:hidden");
                    let callback_canvas = canvas.clone();
                    let workspace = self.clone();
                    let callback = Closure::once_into_js(move || {
                        let _ = callback_canvas.remove_attribute("style");
                        if let Some(renderer) = workspace.state.borrow_mut().renderer.as_mut() {
                            renderer.full_redraw = true;
                        }
                        workspace.schedule_frame();
                    });
                    if web_sys::window()
                        .and_then(|window| {
                            window
                                .request_animation_frame(callback.unchecked_ref())
                                .ok()
                        })
                        .is_none()
                    {
                        let _ = canvas.remove_attribute("style");
                    }
                }
                continue_uploading
            }
        };
        if let Some(layout) = layout_to_publish {
            self.layout.set(Some(layout));
        }
        if continue_uploading {
            self.schedule_frame();
        }
    }
}

fn measured_surface_rect(
    element: &Element,
    workspace: &web_sys::DomRect,
    dpr: f64,
    extent: [u32; 2],
) -> PaneSurfaceRect {
    let rect = element.get_bounding_client_rect();
    let left = ((rect.left() - workspace.left()) * dpr)
        .round()
        .clamp(0.0, f64::from(extent[0])) as u32;
    let top = ((rect.top() - workspace.top()) * dpr)
        .round()
        .clamp(0.0, f64::from(extent[1])) as u32;
    let right = ((rect.right() - workspace.left()) * dpr)
        .round()
        .clamp(f64::from(left), f64::from(extent[0])) as u32;
    let bottom = ((rect.bottom() - workspace.top()) * dpr)
        .round()
        .clamp(f64::from(top), f64::from(extent[1])) as u32;
    PaneSurfaceRect {
        left,
        top,
        width: right.saturating_sub(left),
        height: bottom.saturating_sub(top),
    }
}

fn surface_rect_array(rect: PaneSurfaceRect) -> [i32; 4] {
    [
        rect.left as i32,
        rect.top as i32,
        rect.width as i32,
        rect.height as i32,
    ]
}

#[component]
pub(in crate::app) fn PlaneGlWorkspaceCanvas(workspace: PlaneGlWorkspace) -> impl IntoView {
    let workspace = StoredValue::<PlaneGlWorkspace, LocalStorage>::new_local(workspace);
    let canvas = NodeRef::<leptos::html::Canvas>::new();
    let attached = StoredValue::new_local(false);
    Effect::new(move |_| {
        if attached.get_value() {
            return;
        }
        let Some(canvas) = canvas.get() else {
            return;
        };
        workspace.with_value(|workspace| workspace.attach_canvas(canvas));
        attached.set_value(true);
    });
    on_cleanup(move || workspace.with_value(PlaneGlWorkspace::detach_canvas));
    view! { <canvas class="plane-workspace-canvas" node_ref=canvas></canvas> }
}

pub(super) struct PlaneLayoutRegistration {
    workspace: PlaneGlWorkspace,
    pane_id: PaneId,
    token: u64,
}

impl Drop for PlaneLayoutRegistration {
    fn drop(&mut self) {
        let mut state = self.workspace.state.borrow_mut();
        let current = state
            .layout_anchors
            .get(&self.pane_id)
            .is_some_and(|registered| registered.token == self.token);
        if current {
            state.layout_anchors.remove(&self.pane_id);
        }
        drop(state);
        self.workspace.refresh_resize_observer();
        self.workspace.schedule_frame();
    }
}

/// Component-lifetime handle for one viewport in the shared workspace compositor.
pub(super) struct PlaneGlSurface {
    workspace: PlaneGlWorkspace,
    id: PlaneSurfaceKey,
    token: u64,
}

impl PlaneGlSurface {
    fn owns_surface(&self, state: &WorkspaceGlState) -> bool {
        state
            .surface_anchors
            .get(&self.id)
            .is_some_and(|anchor| anchor.token == self.token)
    }

    pub(super) fn new(
        workspace: PlaneGlWorkspace,
        pane_id: Option<PaneId>,
        plane: newvolim_protocol::OrthogonalPlane,
        anchor: Element,
    ) -> Self {
        workspace.allocate_surface(pane_id, PaneContent::Slice(plane), anchor)
    }

    pub(super) fn install_scene(
        &self,
        width: u32,
        height: u32,
        tiles: &[RawPlaneTile],
        semantic: &RawPlaneSceneTag,
        upload: bool,
    ) -> Result<(), String> {
        let first_from_owner;
        {
            let mut state = self.workspace.state.borrow_mut();
            if !self.owns_surface(&state) {
                return Ok(());
            }
            // A replacement component takes over a stable pane ID while the previous one's scene
            // stays drawn until this first install; that scene's camera belongs to the previous
            // content (another plane, cut or focus) and must not frame this one.
            first_from_owner = state
                .retained
                .get(&self.id)
                .is_none_or(|retained| retained.owner != self.token);
            for tile in tiles {
                if !matches!(tile.values, RawTextureValues::Label(None)) {
                    state.cpu_tiles.insert(tile.key.clone(), tile.clone());
                }
            }
            state.retained.insert(
                self.id,
                RetainedPaneInput {
                    owner: self.token,
                    extent: [width, height],
                    tiles: tiles.to_vec(),
                    camera: None,
                    semantic: semantic.clone(),
                },
            );
            let protected = state
                .retained
                .values()
                .flat_map(|pane| pane.tiles.iter().map(|tile| tile.key.clone()))
                .collect::<KeySet>();
            state.cpu_tiles.retain(|key, _| protected.contains(key));
        }
        let overlays: Vec<(OverlayChannel, PlaneOverlayScene)> = match self.id {
            PlaneSurfaceKey::Pane(pane_id) => self
                .workspace
                .state
                .borrow()
                .overlays
                .iter()
                .filter(|((pane, _), _)| *pane == pane_id)
                .map(|((_, channel), scene)| (*channel, scene.clone()))
                .collect(),
            PlaneSurfaceKey::Ephemeral(_) => Vec::new(),
        };
        if self.workspace.scene_submission_deferred() {
            return Ok(());
        }
        self.workspace.with_renderer(|renderer| {
            renderer.install_scene(self.id, [width, height], tiles, semantic, upload, first_from_owner)?;
            for (channel, scene) in &overlays {
                if renderer
                    .panes
                    .get(&self.id)
                    .is_some_and(|pane| !pane.overlays.contains_key(channel))
                {
                    renderer.set_overlay(self.id, *channel, Some(scene))?;
                }
            }
            Ok(())
        })?;
        self.workspace.schedule_frame();
        Ok(())
    }

    pub(super) fn camera(&self, width: u32, height: u32, frame: [f32; 6]) -> Result<bool, String> {
        let mut state = self.workspace.state.borrow_mut();
        if !self.owns_surface(&state) {
            return Ok(false);
        }
        if let Some(retained) = state.retained.get_mut(&self.id) {
            retained.extent = [width, height];
            retained.camera = Some(frame);
        }
        state.pending_input_at.get_or_insert_with(now);
        drop(state);
        if self.workspace.scene_submission_deferred() {
            return Ok(true);
        }
        let updated = self
            .workspace
            .with_renderer(|renderer| renderer.camera(self.id, [width, height], frame))?;
        if updated {
            self.workspace.schedule_frame();
        }
        Ok(updated)
    }

    pub(super) fn has_texture(&self, key: &RawTextureKey) -> bool {
        let state = self.workspace.state.borrow();
        self.owns_surface(&state)
            && state.renderer.as_ref().is_some_and(|renderer| {
                !renderer.gl.is_context_lost() && renderer.is_resident(key)
            })
    }
}

impl Drop for PlaneGlSurface {
    fn drop(&mut self) {
        let mut state = self.workspace.state.borrow_mut();
        // A replacement component may already own this stable pane ID. Its scene and
        // anchor must survive disposal of the previous component or its async producer.
        if !self.owns_surface(&state) {
            return;
        }
        state.surface_anchors.remove(&self.id);
        state.retained.remove(&self.id);
        let protected = state
            .retained
            .values()
            .flat_map(|pane| pane.tiles.iter().map(|tile| tile.key.clone()))
            .collect::<KeySet>();
        state.cpu_tiles.retain(|key, _| protected.contains(key));
        drop(state);
        self.workspace.refresh_resize_observer();
        let _ = self.workspace.with_renderer(|renderer| {
            renderer.retire(self.id);
            Ok(())
        });
        self.workspace.schedule_frame();
    }
}

struct PaneRenderState {
    rect: [i32; 4],
    extent: [u32; 2],
    scene: Vec<RetainedTile>,
    camera: Option<[f32; 6]>,
    semantic: RawPlaneSceneTag,
    /// One retained GPU overlay per channel, drawn in channel order after the image.
    overlays: std::collections::BTreeMap<OverlayChannel, PlaneOverlayGpu>,
    draw_batches: Vec<RetainedDrawBatch>,
    draw_plan_dirty: bool,
    /// Resident warp volumes (and fields) of this scene in draw order, resolved once per scene or
    /// resource change (`warp_generation`) instead of hashing every tile key on every frame.
    warp_plan: Option<WarpPlan>,
    /// A replacement scene whose textures are still queued for upload. `scene` (the front) keeps
    /// drawing until every staged texture has been admitted (or refused), then the staged scene
    /// replaces it in one frame. Uploads are bounded per frame, so installing a scene of many
    /// non-resident tiles directly showed a black pane that filled in over tens of frames: a
    /// visible flash on every slice step of a many-layer view.
    staged: Option<StagedScene>,
    /// Sequence number of the scene install that produced `scene` (live preview release).
    install_seq: u64,
}

struct StagedScene {
    extent: [u32; 2],
    scene: Vec<RetainedTile>,
    semantic: RawPlaneSceneTag,
    /// The camera the staged scene is framed with when it replaces the front of another owner
    /// (`None`: keep the pane camera, which its own controller keeps current).
    camera: Option<[f32; 6]>,
}

impl PaneRenderState {
    /// Every retained tile: the drawn front and a staged replacement. Resource protection and
    /// eviction consider both; only `scene` is drawn.
    fn retained_tiles(&self) -> impl Iterator<Item = &RetainedTile> {
        self.scene
            .iter()
            .chain(self.staged.iter().flat_map(|staged| staged.scene.iter()))
    }
}

struct WarpPlan {
    generation: u64,
    items: Vec<WarpPlanItem>,
    /// Consecutive items of one layer (field, mapping and style) in one bank, drawn instanced.
    batches: Vec<PaneWarpBatch>,
}

impl WarpPlan {
    fn delete(self, gl: &Gl) {
        for batch in self.batches {
            batch.batch.delete(gl);
        }
    }
}

struct WarpPlanItem {
    tile: usize,
    bank: u64,
    bank_texture: WebGlTexture,
    class: warp_gl::WarpClass,
    slot: u32,
    field: Option<warp_gl::ResidentField>,
}

struct PaneWarpBatch {
    /// First plan item (its tile supplies the layer's uniforms).
    first: usize,
    batch: warp_gl::WarpBatch,
}

struct RetainedDrawBatch {
    bank: u64,
    style_group: usize,
    style_index: usize,
    instances: i32,
    buffer: WebGlBuffer,
    vertex_array: WebGlVertexArrayObject,
    bytes: usize,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum BatchStyleKey {
    Source {
        source: newvolim_protocol::SourceIdentity,
        level: u32,
        source_index: u32,
        kind: TextureKind,
        window: [u32; 2],
        color: [u32; 3],
        opacity: u32,
        inverted: bool,
    },
    Label {
        label: String,
        level: u32,
        content_revision: String,
        presentation: Option<RawLabelPresentationKey>,
        opacity: u32,
        outline: bool,
    },
}

struct PendingUploadFence {
    value: WebGlSync,
    started_at: f64,
    bytes: usize,
}

struct PlaneGlRenderer {
    gl: Gl,
    float_program: Program,
    uint_program: Program,
    label_program: Program,
    overlay_programs: PlaneOverlayPrograms,
    warp_programs: WarpPrograms,
    /// 3D source boxes of B-spline displaced layers, keyed like ordinary scalar textures.
    volumes: KeyMap<ResidentVolume>,
    warp_banks: HashMap<u64, warp_gl::WarpBank>,
    warp_banks_by_class: HashMap<warp_gl::WarpClass, Vec<u64>>,
    next_warp_bank: u64,
    max_3d_texture_size: u32,
    /// The context refused an R16UI warp bank: 16-bit boxes use 32-bit banks.
    u16_warp_banks_refused: bool,
    /// Bumped whenever a warp volume or field becomes resident or is released.
    warp_generation: u64,
    /// Control grids keyed by `instance:dataset:revision`.
    warp_fields: HashMap<String, ResidentField>,
    textures: KeyMap<ResidentTexture>,
    texture_banks: HashMap<u64, TextureArrayBank>,
    banks_by_class: HashMap<TextureArrayClass, Vec<u64>>,
    next_bank_id: u64,
    /// Per-context audit history. A key absent from `textures` may be uploaded again only after
    /// its eviction was recorded here. Context reconstruction creates a fresh renderer/history.
    uploaded_texture_keys: KeySet,
    evicted_texture_keys: KeySet,
    label_presentations: HashMap<RawLabelPresentationKey, ResidentLabelPresentation>,
    texture_bytes: usize,
    clock: u64,
    panes: HashMap<PlaneSurfaceKey, PaneRenderState>,
    last_draw_at: Option<f64>,
    extent: [u32; 2],
    pending_uploads: VecDeque<RawPlaneTile>,
    queued_uploads: KeySet,
    max_viewport_dims: [u32; 2],
    max_texture_size: i32,
    max_array_layers: u32,
    gpu_timer_supported: bool,
    /// Float render targets are available (EXT_color_buffer_float): displaced layers evaluate
    /// their B-spline once per pane pixel in a pre-pass instead of in every overlapping box.
    displacement_prepass: bool,
    displacement_target: Option<warp_gl::DisplacementTarget>,
    gpu_budget_bytes: usize,
    pending_gpu_queries: VecDeque<WebGlQuery>,
    pending_upload_fences: VecDeque<PendingUploadFence>,
    dirty_panes: HashSet<PlaneSurfaceKey>,
    full_redraw: bool,
    /// Live layer preview generation the draw plans were built with.
    preview_generation: u64,
    selected_generation: u64,
}

impl PlaneGlRenderer {
    fn new(canvas: &HtmlCanvasElement) -> Result<Self, String> {
        let gpu_budget_bytes = crate::client_cache_budget::gpu_budget_bytes();
        let options = Object::new();
        for (name, value) in [
            ("alpha", true),
            ("antialias", false),
            ("depth", false),
            // This is a retained multi-viewport compositor. Preserving the framebuffer lets a
            // camera update redraw its one dirty scissor rectangle without resubmitting every
            // unchanged pane. Context loss remains explicitly recoverable from retained scenes.
            ("preserveDrawingBuffer", true),
            ("premultipliedAlpha", true),
        ] {
            js_sys::Reflect::set(
                &options,
                &JsValue::from_str(name),
                &JsValue::from_bool(value),
            )
            .map_err(js_error)?;
        }
        let gl = canvas
            .get_context_with_context_options("webgl2", &options)
            .map_err(js_error)?
            .ok_or_else(|| "ROZT requires WebGL2 for 2D image panes".to_owned())?
            .dyn_into::<Gl>()
            .map_err(|error| js_error(error.into()))?;
        let debug_renderer = gl
            .get_extension("WEBGL_debug_renderer_info")
            .ok()
            .flatten()
            .is_some();
        let gpu_timer_supported = gl
            .get_extension("EXT_disjoint_timer_query_webgl2")
            .ok()
            .flatten()
            .is_some();
        // `localStorage["rozt.warpPrepass"]` = "on" / "off" overrides the default.
        let prepass_setting = web_sys::window()
            .and_then(|window| window.local_storage().ok().flatten())
            .and_then(|storage| storage.get_item("rozt.warpPrepass").ok().flatten());
        let prepass_wanted = match prepass_setting.as_deref() {
            Some("on") => true,
            Some("off") => false,
            _ => WARP_PREPASS_DEFAULT,
        };
        let displacement_prepass = prepass_wanted
            && gl
                .get_extension("EXT_color_buffer_float")
                .ok()
                .flatten()
                .is_some();
        let max_viewport = gl.get_parameter(Gl::MAX_VIEWPORT_DIMS).map_err(js_error)?;
        let max_viewport = Int32Array::new(&max_viewport);
        let max_viewport_dims = [
            max_viewport.get_index(0).max(0) as u32,
            max_viewport.get_index(1).max(0) as u32,
        ];
        let max_texture_size = gl
            .get_parameter(Gl::MAX_TEXTURE_SIZE)
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(4096.0)
            .max(1.0) as i32;
        let max_3d_texture_size = gl
            .get_parameter(Gl::MAX_3D_TEXTURE_SIZE)
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(256.0)
            .max(1.0) as u32;
        let max_array_layers = gl
            .get_parameter(Gl::MAX_ARRAY_TEXTURE_LAYERS)
            .ok()
            .and_then(|value| value.as_f64())
            .unwrap_or(256.0)
            .max(1.0) as u32;
        let context = ContextTelemetry {
            vendor: gl_string(&gl, Gl::VENDOR),
            renderer: gl_string(&gl, Gl::RENDERER),
            unmasked_vendor: debug_renderer.then(|| gl_string(&gl, 0x9245)),
            unmasked_renderer: debug_renderer.then(|| gl_string(&gl, 0x9246)),
            max_viewport_dims,
        };
        let float_program = Program::new(&gl, FLOAT_SHADER, false)?;
        let uint_program = Program::new(&gl, UINT_SHADER, false)?;
        let label_program = Program::new(&gl, LABEL_SHADER, true)?;
        let overlay_programs = PlaneOverlayPrograms::new(&gl)?;
        let warp_programs = WarpPrograms::new(&gl)?;
        TELEMETRY.with(|value| {
            let mut value = value.borrow_mut();
            value.contexts_created += 1;
            value.gpu_budget_bytes = gpu_budget_bytes;
            value.contexts.push_back(context);
            if value.contexts.len() > 16 {
                value.contexts.pop_front();
            }
        });
        Ok(Self {
            gl,
            float_program,
            uint_program,
            label_program,
            overlay_programs,
            warp_programs,
            volumes: KeyMap::default(),
            warp_banks: HashMap::new(),
            warp_banks_by_class: HashMap::new(),
            next_warp_bank: 1,
            max_3d_texture_size,
            u16_warp_banks_refused: false,
            warp_generation: 0,
            warp_fields: HashMap::new(),
            textures: KeyMap::default(),
            texture_banks: HashMap::new(),
            banks_by_class: HashMap::new(),
            next_bank_id: 1,
            uploaded_texture_keys: KeySet::default(),
            evicted_texture_keys: KeySet::default(),
            label_presentations: HashMap::new(),
            texture_bytes: 0,
            clock: 0,
            panes: HashMap::new(),
            last_draw_at: None,
            extent: [0, 0],
            pending_uploads: VecDeque::new(),
            queued_uploads: KeySet::default(),
            max_viewport_dims,
            max_texture_size,
            max_array_layers,
            gpu_timer_supported,
            displacement_prepass,
            displacement_target: None,
            gpu_budget_bytes,
            pending_gpu_queries: VecDeque::new(),
            pending_upload_fences: VecDeque::new(),
            dirty_panes: HashSet::new(),
            full_redraw: true,
            preview_generation: 0,
            selected_generation: 0,
        })
    }

    fn label_presentation_bytes(&self) -> usize {
        self.label_presentations
            .values()
            .map(|resource| resource.bytes)
            .sum()
    }

    fn overlay_bytes(&self) -> usize {
        self.panes
            .values()
            .flat_map(|pane| pane.overlays.values())
            .map(PlaneOverlayGpu::byte_len)
            .sum()
    }

    fn instance_bytes(&self) -> usize {
        let tiles = self
            .panes
            .values()
            .flat_map(|pane| pane.draw_batches.iter())
            .map(|batch| batch.bytes)
            .sum::<usize>();
        let warps = self
            .panes
            .values()
            .filter_map(|pane| pane.warp_plan.as_ref())
            .flat_map(|plan| plan.batches.iter())
            .map(|batch| batch.batch.bytes())
            .sum::<usize>();
        tiles + warps
    }

    fn gpu_bytes(&self) -> usize {
        self.texture_bytes
            .saturating_add(self.warp_field_bytes())
            .saturating_add(self.label_presentation_bytes())
            .saturating_add(self.overlay_bytes())
            .saturating_add(self.instance_bytes())
    }

    fn record_gpu_high_water(&self) {
        let bytes = self.gpu_bytes();
        TELEMETRY.with(|telemetry| {
            let mut telemetry = telemetry.borrow_mut();
            telemetry.gpu_bytes_high_water = telemetry.gpu_bytes_high_water.max(bytes);
        });
    }

    fn install_scene(
        &mut self,
        surface: PlaneSurfaceKey,
        pane_extent: [u32; 2],
        tiles: &[RawPlaneTile],
        semantic: &RawPlaneSceneTag,
        upload: bool,
        first_from_owner: bool,
    ) -> Result<bool, String> {
        // A first scene from a new owner is framed by its own tiles' camera, never by the camera
        // left in the pane by the previous owner's content.
        let owner_camera = if first_from_owner {
            tiles.iter().find_map(camera_from_tile)
        } else {
            None
        };
        for presentation in tiles
            .iter()
            .filter_map(|tile| tile.label_presentation.as_ref())
        {
            if !self.label_presentations.contains_key(&presentation.key) {
                let resource = self.upload_label_presentation(presentation)?;
                self.label_presentations
                    .insert(presentation.key.clone(), resource);
                self.record_gpu_high_water();
            }
        }
        let next_scene = tiles.iter().map(RetainedTile::from).collect::<Vec<_>>();
        let same_geometry = |current: &[RetainedTile], next: &[RetainedTile]| {
            current.len() == next.len()
                && current
                    .iter()
                    .zip(next)
                    .all(|(current, next)| current.same_resource_geometry(next))
        };
        if let Some(pane) = self.panes.get_mut(&surface) {
            if let Some(staged) = pane.staged.as_mut() {
                if staged.semantic == *semantic && same_geometry(&staged.scene, &next_scene) {
                    // The pending replacement only changed presentation; it stays staged.
                    staged.extent = pane_extent;
                    if owner_camera.is_some() {
                        staged.camera = owner_camera;
                    }
                    for (current, next) in staged.scene.iter_mut().zip(next_scene) {
                        current.apply_display(next);
                    }
                    return Ok(!self.pending_uploads.is_empty());
                }
                // Superseded: the newest scene decides below whether it must be staged.
                pane.staged = None;
            }
        }
        if let Some(pane) = self.panes.get_mut(&surface) {
            let same_retained_scene = pane.camera.is_some()
                && pane.semantic == *semantic
                && pane.scene.len() == next_scene.len()
                && pane
                    .scene
                    .iter()
                    .zip(&next_scene)
                    .all(|(current, next)| current.same_resource_geometry(next));
            if same_retained_scene {
                pane.extent = pane_extent;
                if owner_camera.is_some() {
                    pane.camera = owner_camera;
                }
                for (current, next) in pane.scene.iter_mut().zip(next_scene) {
                    current.apply_display(next);
                }
                pane.draw_plan_dirty = true;
                TELEMETRY.with(|value| value.borrow_mut().display_updates += 1);
                self.dirty_panes.insert(surface);
                self.evict_unused_label_presentations();
                self.evict_unused_warp_fields();
                return Ok(!self.pending_uploads.is_empty());
            }
        }
        // Keep drawing the current front while the replacement's textures upload, unless the
        // front draws nothing yet (first scene, or a pane that was blank anyway).
        let replacement_pending = upload
            && tiles.iter().any(|tile| {
                !matches!(tile.values, RawTextureValues::Label(None)) && !self.is_resident(&tile.key)
            });
        let front_drawn = self
            .panes
            .get(&surface)
            .is_some_and(|pane| !pane.scene.is_empty() && pane.camera.is_some());
        if replacement_pending && front_drawn {
            let pane = self.panes.get_mut(&surface).expect("front pane exists");
            pane.staged = Some(StagedScene {
                extent: pane_extent,
                scene: next_scene,
                semantic: semantic.clone(),
                camera: owner_camera,
            });
            self.queue_uploads(tiles);
            TELEMETRY.with(|value| value.borrow_mut().staged_scene_installs += 1);
            self.evict_unused();
            self.evict_unused_label_presentations();
            self.evict_unused_warp_fields();
            return Ok(!self.pending_uploads.is_empty());
        }
        let mut previous = self.panes.remove(&surface);
        let old_rect = previous.as_ref().map_or([0, 0, 0, 0], |pane| pane.rect);
        let camera = owner_camera.or_else(|| {
            previous
                .as_ref()
                .and_then(|pane| pane.camera)
                .or_else(|| tiles.iter().find_map(camera_from_tile))
        });
        if let Some(pane) = previous.as_mut() {
            for batch in pane.draw_batches.drain(..) {
                self.gl.delete_buffer(Some(&batch.buffer));
                self.gl.delete_vertex_array(Some(&batch.vertex_array));
            }
            if let Some(plan) = pane.warp_plan.take() {
                plan.delete(&self.gl);
            }
        }
        let overlays = previous.map(|pane| pane.overlays).unwrap_or_default();
        self.panes.insert(
            surface,
            PaneRenderState {
                rect: old_rect,
                extent: pane_extent,
                scene: next_scene,
                camera,
                semantic: semantic.clone(),
                overlays,
                draw_batches: Vec::new(),
                draw_plan_dirty: true,
                warp_plan: None,
                staged: None,
                install_seq: next_install_seq(),
            },
        );
        self.dirty_panes.insert(surface);
        if upload {
            self.queue_uploads(tiles);
        } else {
            self.retain_protected_uploads();
        }
        TELEMETRY.with(|value| value.borrow_mut().scene_installs += 1);
        self.evict_unused();
        self.evict_unused_label_presentations();
        self.evict_unused_warp_fields();
        Ok(!self.pending_uploads.is_empty())
    }

    fn set_overlay(
        &mut self,
        surface: PlaneSurfaceKey,
        channel: OverlayChannel,
        scene: Option<&PlaneOverlayScene>,
    ) -> Result<(), String> {
        let Some(_) = self.panes.get(&surface) else {
            // The semantic producer may run before the image surface mounts. Workspace CPU state
            // retains it and context/surface installation replays it later.
            return Ok(());
        };
        if let Some(scene) = scene {
            let previous = self
                .panes
                .get(&surface)
                .and_then(|pane| pane.overlays.get(&channel))
                .map_or(0, PlaneOverlayGpu::byte_len);
            let next = PlaneOverlayGpu::scene_byte_len(scene);
            self.admit_auxiliary_bytes(next.saturating_sub(previous))?;
        }
        let pane = self
            .panes
            .get_mut(&surface)
            .expect("pane existence checked above");
        if let Some(scene) = scene {
            let mut overlay = pane.overlays.remove(&channel).unwrap_or_default();
            let bytes = match overlay.upload(&self.gl, scene) {
                Ok(bytes) => bytes,
                Err(message) => {
                    pane.overlays.insert(channel, overlay);
                    return Err(message);
                }
            };
            TELEMETRY.with(|telemetry| {
                let mut telemetry = telemetry.borrow_mut();
                telemetry.overlay_scene_installs += 1;
                telemetry.overlay_upload_bytes =
                    telemetry.overlay_upload_bytes.saturating_add(bytes as u64);
            });
            pane.overlays.insert(channel, overlay);
        } else if let Some(mut overlay) = pane.overlays.remove(&channel) {
            overlay.delete(&self.gl);
        }
        self.dirty_panes.insert(surface);
        self.record_gpu_high_water();
        Ok(())
    }

    fn camera(
        &mut self,
        surface: PlaneSurfaceKey,
        pane_extent: [u32; 2],
        frame: [f32; 6],
    ) -> Result<bool, String> {
        let Some(pane) = self.panes.get_mut(&surface) else {
            return Ok(false);
        };
        pane.extent = pane_extent;
        pane.camera = Some(frame);
        if let Some(staged) = pane.staged.as_mut() {
            // The owner's newest camera supersedes the one its staged first scene was built with.
            staged.camera = None;
        }
        self.dirty_panes.insert(surface);
        TELEMETRY.with(|value| value.borrow_mut().camera_updates += 1);
        Ok(true)
    }

    fn set_layout(
        &mut self,
        extent: [u32; 2],
        layouts: &[(PlaneSurfaceKey, [i32; 4])],
    ) -> Result<(), String> {
        if extent[0] > self.max_viewport_dims[0] || extent[1] > self.max_viewport_dims[1] {
            return Err(format!(
                "workspace backing extent {}x{} exceeds WebGL MAX_VIEWPORT_DIMS {}x{}",
                extent[0], extent[1], self.max_viewport_dims[0], self.max_viewport_dims[1]
            ));
        }
        let extent_changed = self.extent != extent;
        self.extent = extent;
        // Backend/layout transitions are atomic. A pane omitted from this revision must stop
        // drawing immediately; retaining its last rectangle would leak 2D pixels beneath a newly
        // assigned WebGPU/server-volume or DOM pane until component cleanup happened to run.
        let old_layout = self
            .panes
            .iter()
            .map(|(surface, pane)| (*surface, pane.rect))
            .collect::<HashMap<_, _>>();
        for pane in self.panes.values_mut() {
            pane.rect = [0, 0, 0, 0];
        }
        for (surface, rect) in layouts {
            if let Some(pane) = self.panes.get_mut(surface) {
                pane.rect = *rect;
                pane.extent = [rect[2].max(1) as u32, rect[3].max(1) as u32];
            }
        }
        let layout_changed = self
            .panes
            .iter()
            .any(|(surface, pane)| old_layout.get(surface).copied() != Some(pane.rect));
        if extent_changed || layout_changed {
            self.full_redraw = true;
        }
        Ok(())
    }

    fn retire(&mut self, surface: PlaneSurfaceKey) {
        if let Some(mut pane) = self.panes.remove(&surface) {
            for batch in pane.draw_batches.drain(..) {
                self.gl.delete_buffer(Some(&batch.buffer));
                self.gl.delete_vertex_array(Some(&batch.vertex_array));
            }
            if let Some(plan) = pane.warp_plan.take() {
                plan.delete(&self.gl);
            }
            for (_, mut overlay) in std::mem::take(&mut pane.overlays) {
                overlay.delete(&self.gl);
            }
        }
        self.dirty_panes.remove(&surface);
        self.full_redraw = true;
        self.retain_protected_uploads();
        self.evict_unused();
        self.evict_unused_label_presentations();
        self.evict_unused_warp_fields();
    }

    fn protected_keys(&self) -> KeySet {
        self.panes
            .values()
            .flat_map(|pane| pane.retained_tiles().map(|tile| tile.key.clone()))
            .collect()
    }

    /// Queue the non-resident textures of `tiles` and drop queued uploads no retained scene
    /// references any more.
    fn queue_uploads(&mut self, tiles: &[RawPlaneTile]) {
        for tile in tiles {
            let has_values = !matches!(tile.values, RawTextureValues::Label(None));
            if has_values
                && !self.is_resident(&tile.key)
                && self.queued_uploads.insert(tile.key.clone())
            {
                self.pending_uploads.push_back(tile.clone());
            }
        }
        self.retain_protected_uploads();
    }

    fn retain_protected_uploads(&mut self) {
        let current = self.protected_keys();
        self.pending_uploads
            .retain(|tile| current.contains(&tile.key));
        self.queued_uploads.retain(|key| current.contains(key));
    }

    /// Replace each front by its staged scene once no staged texture is still queued: every one
    /// was uploaded, or refused (a refused tile is not drawn, as for a directly installed scene).
    fn promote_staged_scenes(&mut self) {
        let ready = self
            .panes
            .iter()
            .filter(|(_, pane)| {
                pane.staged.as_ref().is_some_and(|staged| {
                    staged
                        .scene
                        .iter()
                        .all(|tile| !self.queued_uploads.contains(&tile.key))
                })
            })
            .map(|(surface, _)| *surface)
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return;
        }
        for surface in ready {
            let pane = self.panes.get_mut(&surface).expect("ready pane exists");
            let staged = pane.staged.take().expect("ready pane has a staged scene");
            for batch in pane.draw_batches.drain(..) {
                self.gl.delete_buffer(Some(&batch.buffer));
                self.gl.delete_vertex_array(Some(&batch.vertex_array));
            }
            if let Some(plan) = pane.warp_plan.take() {
                plan.delete(&self.gl);
            }
            pane.scene = staged.scene;
            pane.semantic = staged.semantic;
            if let Some(camera) = staged.camera {
                pane.camera = Some(camera);
            }
            pane.install_seq = next_install_seq();
            pane.extent = staged.extent;
            pane.draw_plan_dirty = true;
            self.dirty_panes.insert(surface);
            TELEMETRY.with(|value| value.borrow_mut().scene_installs += 1);
        }
        self.evict_unused();
        self.evict_unused_label_presentations();
        self.evict_unused_warp_fields();
    }

    fn drain_uploads(&mut self) -> Result<usize, String> {
        let mut admitted_bytes = 0usize;
        let mut admitted_items = 0usize;
        while let Some(tile) = self.pending_uploads.front() {
            let bytes = texture_bytes(tile);
            let over_items = admitted_items >= MAX_UPLOAD_ITEMS_PER_FRAME;
            let over_bytes = admitted_bytes.saturating_add(bytes) > MAX_UPLOAD_BYTES_PER_FRAME;
            if admitted_items > 0 && (over_items || over_bytes) {
                break;
            }
            if admitted_items == 0 && MAX_UPLOAD_ITEMS_PER_FRAME == 0 {
                break;
            }
            let tile = self.pending_uploads.pop_front().expect("front existed");
            self.queued_uploads.remove(&tile.key);
            if !self.is_resident(&tile.key) {
                // One tile that cannot be admitted must not blank every pane: skip it (it is not
                // drawn) and keep uploading and drawing the rest.
                if let Err(message) = self.upload(&tile) {
                    let skipped = TELEMETRY.with(|value| {
                        let mut value = value.borrow_mut();
                        value.skipped_uploads = value.skipped_uploads.saturating_add(1);
                        value.skipped_uploads
                    });
                    if skipped.is_power_of_two() {
                        web_sys::console::warn_1(&JsValue::from_str(&format!(
                            "plane tile not uploaded ({skipped} so far): {message}"
                        )));
                    }
                    continue;
                }
            }
            admitted_bytes = admitted_bytes.saturating_add(bytes);
            admitted_items += 1;
        }
        if !self.pending_uploads.is_empty() {
            TELEMETRY.with(|value| value.borrow_mut().upload_budget_yields += 1);
        }
        self.promote_staged_scenes();
        Ok(admitted_bytes)
    }

    fn is_resident(&self, key: &RawTextureKey) -> bool {
        self.textures.contains_key(key) || self.volumes.contains_key(key)
    }

    /// A free slot for `tile`'s box in a bank of its exact shape and format; a new bank is
    /// admitted against the GPU budget like any other visible resource.
    fn allocate_warp_slot(&mut self, tile: &RawPlaneTile) -> Result<(u64, u32), String> {
        let mut class = warp_gl::WarpClass::of(tile)?;
        if class.format == warp_gl::WarpFormat::U16 && self.u16_warp_banks_refused {
            class.format = warp_gl::WarpFormat::U32;
        }
        let existing = self
            .warp_banks_by_class
            .get(&class)
            .into_iter()
            .flatten()
            .copied()
            .find(|id| self.warp_banks.get(id).is_some_and(|bank| !bank.free.is_empty()));
        let id = match existing {
            Some(id) => id,
            None => {
                const WARP_BANK_SLOTS: u32 = 16;
                let capacity = (self.max_3d_texture_size / class.size[2].max(1)).clamp(1, WARP_BANK_SLOTS);
                self.admit_auxiliary_bytes(class.slot_bytes() * capacity as usize)?;
                let bank = match warp_gl::WarpBank::new(&self.gl, class, capacity) {
                    Ok(bank) => bank,
                    Err(_) if class.format == warp_gl::WarpFormat::U16 => {
                        // R16UI is core WebGL2; should a context still refuse it, keep 16-bit
                        // boxes in 32-bit banks.
                        self.u16_warp_banks_refused = true;
                        class.format = warp_gl::WarpFormat::U32;
                        warp_gl::WarpBank::new(&self.gl, class, capacity)?
                    }
                    Err(message) => return Err(message),
                };
                let id = self.next_warp_bank;
                self.next_warp_bank = self.next_warp_bank.wrapping_add(1).max(1);
                self.texture_bytes = self.texture_bytes.saturating_add(bank.bytes);
                self.warp_banks.insert(id, bank);
                self.warp_banks_by_class.entry(class).or_default().push(id);
                id
            }
        };
        let bank = self.warp_banks.get_mut(&id).expect("bank present");
        let slot = bank.free.pop().expect("bank has a free slot");
        bank.live += 1;
        Ok((id, slot))
    }

    fn release_warp_slot(&mut self, id: u64, slot: u32) {
        let Some(bank) = self.warp_banks.get_mut(&id) else {
            return;
        };
        bank.free.push(slot);
        bank.live = bank.live.saturating_sub(1);
        if bank.live == 0 {
            let bank = self.warp_banks.remove(&id).expect("bank present");
            self.texture_bytes = self.texture_bytes.saturating_sub(bank.bytes);
            if let Some(ids) = self.warp_banks_by_class.get_mut(&bank.class) {
                ids.retain(|value| *value != id);
            }
            bank.delete(&self.gl);
        }
    }

    fn upload_warp_volume(&mut self, tile: &RawPlaneTile) -> Result<(), String> {
        let byte_len = texture_bytes(tile);
        let reupload = self.uploaded_texture_keys.contains(&tile.key);
        let explained_reupload = reupload && self.evicted_texture_keys.remove(&tile.key);
        self.clock = self.clock.wrapping_add(1);
        let (bank, slot) = self.allocate_warp_slot(tile)?;
        let uploaded = self
            .warp_banks
            .get(&bank)
            .ok_or("warp bank vanished")
            .map_err(str::to_owned)
            .and_then(|resident| resident.upload(&self.gl, slot, tile));
        if let Err(message) = uploaded {
            self.release_warp_slot(bank, slot);
            return Err(message);
        }
        self.volumes.insert(tile.key.clone(), ResidentVolume { bank, slot, used: self.clock });
        self.warp_generation = self.warp_generation.wrapping_add(1);
        for (surface, pane) in &mut self.panes {
            if pane.scene.iter().any(|item| item.key == tile.key) {
                self.dirty_panes.insert(*surface);
            }
        }
        self.uploaded_texture_keys.insert(tile.key.clone());
        self.record_gpu_high_water();
        TELEMETRY.with(|value| {
            let mut value = value.borrow_mut();
            value.texture_uploads += 1;
            value.warp_volume_uploads += 1;
            value.upload_bytes = value.upload_bytes.saturating_add(byte_len as u64);
            if reupload {
                value.resource_reuploads += 1;
                if explained_reupload {
                    value.explained_resource_reuploads += 1;
                } else {
                    value.unexplained_resource_reuploads += 1;
                }
            }
        });
        Ok(())
    }

    /// Resident scalar resources (2D array layers and warp volumes) that no retained pane scene
    /// references, least recently used first. One scan and sort serves a whole eviction run:
    /// array layers free GPU bytes only when their bank empties, so a run may evict many
    /// resources, and rescanning every resident key per eviction made uploads at the budget
    /// quadratic in the cache size.
    fn lru_unprotected(&self, protected: &KeySet) -> Vec<RawTextureKey> {
        let layers = self
            .textures
            .iter()
            .filter(|(key, _)| !protected.contains(*key))
            .map(|(key, texture)| (texture.used, key));
        let volumes = self
            .volumes
            .iter()
            .filter(|(key, _)| !protected.contains(*key))
            .map(|(key, volume)| (volume.used, key));
        let mut candidates = layers.chain(volumes).collect::<Vec<_>>();
        candidates.sort_unstable_by_key(|(used, _)| *used);
        candidates.into_iter().map(|(_, key)| key.clone()).collect()
    }

    /// At the GPU budget, free layers of `class` by evicting its least recently used unprotected
    /// textures: the new tile reuses an existing bank slot, no bytes are admitted and no other
    /// class's cache is touched. Evicts enough for every queued upload of the class at once, so
    /// a burst of new tiles (a plane step of a resliced layer) costs one scan, not one per tile.
    fn recycle_array_layers(&mut self, class: TextureArrayClass) -> bool {
        let wanted = 1 + self
            .pending_uploads
            .iter()
            .filter(|tile| tile.warp.is_none() && texture_array_class(tile) == class)
            .count();
        let protected = self.protected_keys();
        let mut candidates = self
            .textures
            .iter()
            .filter(|(key, texture)| {
                !protected.contains(*key)
                    && self
                        .texture_banks
                        .get(&texture.bank)
                        .is_some_and(|bank| bank.class == class)
            })
            .map(|(key, texture)| (texture.used, key.clone()))
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return false;
        }
        let count = wanted.min(candidates.len());
        candidates.select_nth_unstable_by_key(count - 1, |(used, _)| *used);
        for (_, key) in candidates.into_iter().take(count) {
            self.evict(&key);
        }
        true
    }

    fn evict_unused_warp_fields(&mut self) {
        let referenced = self
            .panes
            .values()
            .flat_map(|pane| pane.retained_tiles())
            .filter_map(|tile| tile.warp.as_ref())
            .filter_map(|spec| warp_gl::field_key(spec))
            .map(str::to_owned)
            .collect::<HashSet<_>>();
        let stale = self
            .warp_fields
            .keys()
            .filter(|key| !referenced.contains(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale {
            if let Some(field) = self.warp_fields.remove(&key) {
                self.warp_generation = self.warp_generation.wrapping_add(1);
                warp_gl::delete_field(&self.gl, field);
            }
        }
    }

    fn warp_field_bytes(&self) -> usize {
        self.warp_fields.values().map(|field| field.bytes).sum()
    }

    fn upload(&mut self, tile: &RawPlaneTile) -> Result<(), String> {
        if tile.warp.is_some() {
            return self.upload_warp_volume(tile);
        }
        let byte_len = texture_bytes(tile);
        let reupload = self.uploaded_texture_keys.contains(&tile.key);
        let explained_reupload = reupload && self.evicted_texture_keys.remove(&tile.key);
        self.gl.pixel_storei(Gl::UNPACK_ALIGNMENT, 1);
        let (storage_kind, internal, format, value_type) = match &tile.values {
            RawTextureValues::Source(values) => match values.as_ref() {
                SourceChunkValues::U8(_) => (
                    TextureStorageKind::U8,
                    Gl::R8UI,
                    Gl::RED_INTEGER,
                    Gl::UNSIGNED_BYTE,
                ),
                SourceChunkValues::U16(_) => (
                    TextureStorageKind::U16,
                    Gl::R16UI,
                    Gl::RED_INTEGER,
                    Gl::UNSIGNED_SHORT,
                ),
                SourceChunkValues::U32(_) => (
                    TextureStorageKind::U32,
                    Gl::R32UI,
                    Gl::RED_INTEGER,
                    Gl::UNSIGNED_INT,
                ),
                SourceChunkValues::F32(_) => {
                    (TextureStorageKind::F32, Gl::R32F, Gl::RED, Gl::FLOAT)
                }
            },
            RawTextureValues::Label(Some(_)) => (
                TextureStorageKind::Label,
                Gl::RG32UI,
                Gl::RG_INTEGER,
                Gl::UNSIGNED_INT,
            ),
            RawTextureValues::Label(None) => return Ok(()),
        };
        let class = texture_array_class(tile);
        debug_assert_eq!(class.kind, storage_kind);
        let pixels = (tile.width as usize)
            .saturating_mul(tile.height as usize)
            .max(1);
        let bytes_per_pixel = byte_len / pixels;
        let layer_bytes = (class.width as usize)
            .saturating_mul(class.height as usize)
            .saturating_mul(bytes_per_pixel);
        let (bank_id, layer) = self.allocate_array_layer(class, internal, layer_bytes)?;
        let texture = &self
            .texture_banks
            .get(&bank_id)
            .expect("allocated bank exists")
            .value;
        self.gl.bind_texture(Gl::TEXTURE_2D_ARRAY, Some(texture));
        match &tile.values {
            RawTextureValues::Source(values) => match values.as_ref() {
                SourceChunkValues::U8(values) => unsafe {
                    let view = Uint8Array::view(values);
                    self.upload_array_view(tile, layer, format, value_type, view.unchecked_ref())?;
                },
                SourceChunkValues::U16(values) => unsafe {
                    let view = Uint16Array::view(values);
                    self.upload_array_view(tile, layer, format, value_type, view.unchecked_ref())?;
                },
                SourceChunkValues::U32(values) => unsafe {
                    let view = Uint32Array::view(values);
                    self.upload_array_view(tile, layer, format, value_type, view.unchecked_ref())?;
                },
                SourceChunkValues::F32(values) => unsafe {
                    let view = Float32Array::view(values);
                    self.upload_array_view(tile, layer, format, value_type, view.unchecked_ref())?;
                },
            },
            RawTextureValues::Label(Some(values)) => unsafe {
                let view = Uint32Array::view(values);
                self.upload_array_view(tile, layer, format, value_type, view.unchecked_ref())?;
            },
            RawTextureValues::Label(None) => unreachable!(),
        }
        self.clock = self.clock.wrapping_add(1);
        self.textures.insert(
            tile.key.clone(),
            ResidentTexture {
                bank: bank_id,
                layer,
                uv_scale: [
                    tile.width as f32 / class.width as f32,
                    tile.height as f32 / class.height as f32,
                ],
                used: self.clock,
            },
        );
        for (surface, pane) in &mut self.panes {
            if pane.scene.iter().any(|item| item.key == tile.key) {
                pane.draw_plan_dirty = true;
                self.dirty_panes.insert(*surface);
            }
        }
        self.uploaded_texture_keys.insert(tile.key.clone());
        self.record_gpu_high_water();
        TELEMETRY.with(|value| {
            let mut value = value.borrow_mut();
            value.texture_uploads += 1;
            value.upload_bytes = value.upload_bytes.saturating_add(byte_len as u64);
            if reupload {
                value.resource_reuploads += 1;
                if explained_reupload {
                    value.explained_resource_reuploads += 1;
                } else {
                    value.unexplained_resource_reuploads += 1;
                }
            }
        });
        Ok(())
    }

    fn upload_label_presentation(
        &mut self,
        presentation: &RawLabelPresentation,
    ) -> Result<ResidentLabelPresentation, String> {
        let mut flags = HashMap::<u64, u32>::new();
        for id in presentation.selected.iter().copied() {
            *flags.entry(id).or_default() |= 1;
        }
        for id in presentation.hovered.iter().copied() {
            *flags.entry(id).or_default() |= 2;
        }
        let mut entries = flags.into_iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(id, _)| *id);
        if entries.len() > i32::MAX as usize {
            return Err("label presentation lookup exceeds WebGL indexing limits".to_owned());
        }
        let count = entries.len() as i32;
        let width = (count.max(1)).min(self.max_texture_size);
        let height = (count.max(1) + width - 1) / width;
        if height > self.max_texture_size {
            return Err(format!(
                "label presentation requires {count} identities, above the WebGL lookup capacity"
            ));
        }
        let byte_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4)
            .saturating_mul(std::mem::size_of::<u32>());
        self.admit_auxiliary_bytes(byte_len)?;
        let mut words = vec![0_u32; (width * height * 4) as usize];
        for (index, (id, entry_flags)) in entries.into_iter().enumerate() {
            words[index * 4] = id as u32;
            words[index * 4 + 1] = (id >> 32) as u32;
            words[index * 4 + 2] = entry_flags;
        }
        let texture = self
            .gl
            .create_texture()
            .ok_or_else(|| "WebGL could not allocate a label presentation texture".to_owned())?;
        self.gl.bind_texture(Gl::TEXTURE_2D, Some(&texture));
        self.gl
            .tex_parameteri(Gl::TEXTURE_2D, Gl::TEXTURE_MIN_FILTER, Gl::NEAREST as i32);
        self.gl
            .tex_parameteri(Gl::TEXTURE_2D, Gl::TEXTURE_MAG_FILTER, Gl::NEAREST as i32);
        self.gl
            .tex_parameteri(Gl::TEXTURE_2D, Gl::TEXTURE_WRAP_S, Gl::CLAMP_TO_EDGE as i32);
        self.gl
            .tex_parameteri(Gl::TEXTURE_2D, Gl::TEXTURE_WRAP_T, Gl::CLAMP_TO_EDGE as i32);
        self.gl
            .tex_storage_2d(Gl::TEXTURE_2D, 1, Gl::RGBA32UI, width, height);
        unsafe {
            let view = Uint32Array::view(&words);
            self.gl
                .tex_sub_image_2d_with_i32_and_i32_and_u32_and_type_and_opt_array_buffer_view(
                    Gl::TEXTURE_2D,
                    0,
                    0,
                    0,
                    width,
                    height,
                    Gl::RGBA_INTEGER,
                    Gl::UNSIGNED_INT,
                    Some(view.unchecked_ref()),
                )
                .map_err(js_error)?;
        }
        Ok(ResidentLabelPresentation {
            value: texture,
            size: [width, height],
            count,
            isolate: presentation.isolate,
            bytes: byte_len,
        })
    }

    /// Hard GPU ceiling for resources of the scenes on screen (the budget bounds the cache).
    fn visible_scene_ceiling(&self) -> usize {
        self.gpu_budget_bytes
            .saturating_mul(4)
            .max(VISIBLE_SCENE_FLOOR_BYTES)
    }

    fn admit_auxiliary_bytes(&mut self, bytes: usize) -> Result<(), String> {
        if bytes > self.gpu_budget_bytes {
            return Err(format!(
                "retained plane auxiliary resource requires {bytes} bytes, above the {}-byte GPU budget",
                self.gpu_budget_bytes
            ));
        }
        if self.gpu_bytes().saturating_add(bytes) <= self.gpu_budget_bytes {
            return Ok(());
        }
        let protected = self.protected_keys();
        for key in self.lru_unprotected(&protected) {
            self.evict(&key);
            if self.gpu_bytes().saturating_add(bytes) <= self.gpu_budget_bytes {
                return Ok(());
            }
        }
        // Only resources of the scenes on screen remain. The budget bounds what is *cached*;
        // refusing the visible scene would blank every pane (e.g. many displaced instances, each
        // with 3D warp volumes). Allow the visible scene up to a hard multiple of the budget;
        // real GPU pressure still lowers the budget through context loss.
        let ceiling = self.visible_scene_ceiling();
        if self.gpu_bytes().saturating_add(bytes) > ceiling {
            return Err(format!(
                "visible plane scene exceeds the {ceiling}-byte GPU ceiling"
            ));
        }
        Ok(())
    }

    fn evict_unused_label_presentations(&mut self) {
        let protected = self
            .panes
            .values()
            .flat_map(|pane| pane.retained_tiles())
            .filter_map(|tile| tile.label_presentation.as_ref())
            .collect::<HashSet<_>>();
        self.label_presentations.retain(|key, resource| {
            if protected.contains(key) {
                true
            } else {
                self.gl.delete_texture(Some(&resource.value));
                false
            }
        });
    }

    /// Take a free layer of a bank of `class`, if any.
    fn free_array_layer(&mut self, class: TextureArrayClass) -> Option<(u64, u32)> {
        let bank_id = self
            .banks_by_class
            .get(&class)
            .into_iter()
            .flatten()
            .copied()
            .find(|bank_id| {
                self.texture_banks
                    .get(bank_id)
                    .is_some_and(|bank| !bank.free_layers.is_empty())
            })?;
        let bank = self
            .texture_banks
            .get_mut(&bank_id)
            .expect("indexed array bank exists");
        let layer = bank
            .free_layers
            .pop()
            .expect("bank advertised a free layer");
        bank.live_layers += 1;
        Some((bank_id, layer))
    }

    fn allocate_array_layer(
        &mut self,
        class: TextureArrayClass,
        internal: u32,
        layer_bytes: usize,
    ) -> Result<(u64, u32), String> {
        if let Some(slot) = self.free_array_layer(class) {
            return Ok(slot);
        }
        // At the budget, reuse slots of this class held by unprotected cached tiles before
        // admitting (and evicting for) a new bank.
        if self.gpu_bytes().saturating_add(layer_bytes) > self.gpu_budget_bytes
            && self.recycle_array_layers(class)
        {
            if let Some(slot) = self.free_array_layer(class) {
                return Ok(slot);
            }
        }
        // First reserve the one layer required for correctness. Bank capacity is then expanded
        // only into genuinely free budget, so a nearly-full protected scene cannot fail merely
        // because the batching allocator preferred a larger bank.
        self.admit_auxiliary_bytes(layer_bytes)?;
        // Admission may have evicted an unprotected layer from a compatible bank. Reuse that
        // slot instead of allocating reserved array capacity that is no longer necessary.
        if let Some(slot) = self.free_array_layer(class) {
            return Ok(slot);
        }
        // Count identities, not tile instances: the same immutable texture may
        // appear in multiple panes. Include this upload even though it has just
        // been popped from the pending queue; it remains in the retained scene.
        let missing_scene_layers = self
            .panes
            .values()
            .flat_map(|pane| pane.retained_tiles())
            .filter(|tile| {
                tile.warp.is_none()
                    && tile.array_class == class
                    && !self.textures.contains_key(&tile.key)
            })
            .map(|tile| &tile.key)
            .collect::<HashSet<_>>()
            .len();
        let capacity = crate::plane_renderer_model::texture_bank_capacity(
            layer_bytes,
            missing_scene_layers,
            // The bank holds only layers of the visible scene (capacity is bounded by the
            // missing scene layers), so it may use the visible-scene ceiling like every other
            // visible resource. Sizing it from the cache budget alone refused plain 2D tiles
            // once displaced instances' warp volumes had filled the budget, so an undisplaced
            // image vanished from a pane.
            self.visible_scene_ceiling().saturating_sub(self.gpu_bytes()),
            MAX_TEXTURE_ARRAY_BANK_BYTES,
            self.max_array_layers,
            MAX_INSTANCES_PER_DRAW,
        )
        .ok_or_else(|| "no texture-array capacity for the current scene resource".to_owned())?;
        let bank_bytes = layer_bytes.saturating_mul(capacity as usize);
        let texture = self
            .gl
            .create_texture()
            .ok_or_else(|| "WebGL could not allocate a plane texture-array bank".to_owned())?;
        self.gl.bind_texture(Gl::TEXTURE_2D_ARRAY, Some(&texture));
        for parameter in [Gl::TEXTURE_MIN_FILTER, Gl::TEXTURE_MAG_FILTER] {
            self.gl
                .tex_parameteri(Gl::TEXTURE_2D_ARRAY, parameter, Gl::NEAREST as i32);
        }
        for parameter in [Gl::TEXTURE_WRAP_S, Gl::TEXTURE_WRAP_T] {
            self.gl
                .tex_parameteri(Gl::TEXTURE_2D_ARRAY, parameter, Gl::CLAMP_TO_EDGE as i32);
        }
        self.gl.tex_storage_3d(
            Gl::TEXTURE_2D_ARRAY,
            1,
            internal,
            class.width as i32,
            class.height as i32,
            capacity as i32,
        );
        let bank_id = self.next_bank_id;
        self.next_bank_id = self.next_bank_id.wrapping_add(1).max(1);
        let mut free_layers = (0..capacity).rev().collect::<Vec<_>>();
        let layer = free_layers.pop().expect("new bank has at least one layer");
        self.texture_banks.insert(
            bank_id,
            TextureArrayBank {
                value: texture,
                class,
                free_layers,
                live_layers: 1,
                bytes: bank_bytes,
            },
        );
        self.banks_by_class.entry(class).or_default().push(bank_id);
        self.texture_bytes = self.texture_bytes.saturating_add(bank_bytes);
        Ok((bank_id, layer))
    }

    fn evict(&mut self, key: &RawTextureKey) {
        if let Some(volume) = self.volumes.remove(key) {
            self.warp_generation = self.warp_generation.wrapping_add(1);
            self.release_warp_slot(volume.bank, volume.slot);
            self.evicted_texture_keys.insert(key.clone());
            TELEMETRY.with(|value| value.borrow_mut().evictions += 1);
            return;
        }
        if let Some(texture) = self.textures.remove(key) {
            let mut empty = false;
            if let Some(bank) = self.texture_banks.get_mut(&texture.bank) {
                bank.free_layers.push(texture.layer);
                bank.live_layers = bank.live_layers.saturating_sub(1);
                empty = bank.live_layers == 0;
            }
            if empty {
                if let Some(bank) = self.texture_banks.remove(&texture.bank) {
                    self.gl.delete_texture(Some(&bank.value));
                    self.texture_bytes = self.texture_bytes.saturating_sub(bank.bytes);
                    if let Some(ids) = self.banks_by_class.get_mut(&bank.class) {
                        ids.retain(|id| *id != texture.bank);
                        if ids.is_empty() {
                            self.banks_by_class.remove(&bank.class);
                        }
                    }
                }
            }
            self.evicted_texture_keys.insert(key.clone());
            TELEMETRY.with(|value| value.borrow_mut().evictions += 1);
        }
    }

    fn upload_array_view(
        &self,
        tile: &RawPlaneTile,
        layer: u32,
        format: u32,
        value_type: u32,
        view: &Object,
    ) -> Result<(), String> {
        self.gl
            .tex_sub_image_3d_with_opt_array_buffer_view(
                Gl::TEXTURE_2D_ARRAY,
                0,
                0,
                0,
                layer as i32,
                tile.width as i32,
                tile.height as i32,
                1,
                format,
                value_type,
                Some(view),
            )
            .map_err(js_error)
    }

    fn evict_unused(&mut self) {
        if self.gpu_bytes() <= self.gpu_budget_bytes {
            return;
        }
        let protected = self.protected_keys();
        for key in self.lru_unprotected(&protected) {
            if self.gpu_bytes() <= self.gpu_budget_bytes {
                break;
            }
            self.evict(&key);
        }
    }

    fn poll_gpu_telemetry(&mut self) {
        while let Some(query) = self.pending_gpu_queries.front() {
            let available = self
                .gl
                .get_query_parameter(query, Gl::QUERY_RESULT_AVAILABLE)
                .as_bool()
                .unwrap_or(false);
            if !available {
                break;
            }
            let query = self
                .pending_gpu_queries
                .pop_front()
                .expect("front query existed");
            let disjoint = self
                .gl
                .get_parameter(0x8fbb)
                .ok()
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let elapsed_ms = self
                .gl
                .get_query_parameter(&query, Gl::QUERY_RESULT)
                .as_f64()
                .map(|nanoseconds| nanoseconds / 1_000_000.0);
            self.gl.delete_query(Some(&query));
            TELEMETRY.with(|telemetry| {
                let mut telemetry = telemetry.borrow_mut();
                if disjoint {
                    telemetry.gpu_disjoint_samples += 1;
                } else if let Some(elapsed_ms) = elapsed_ms {
                    telemetry.gpu_samples_ms.push_back(elapsed_ms);
                    if telemetry.gpu_samples_ms.len() > MAX_TELEMETRY_FRAMES {
                        telemetry.gpu_samples_ms.pop_front();
                    }
                }
            });
        }
        while let Some(fence) = self.pending_upload_fences.front() {
            let status = self.gl.client_wait_sync_with_u32(&fence.value, 0, 0);
            if status != Gl::ALREADY_SIGNALED && status != Gl::CONDITION_SATISFIED {
                break;
            }
            let fence = self
                .pending_upload_fences
                .pop_front()
                .expect("front fence existed");
            self.gl.delete_sync(Some(&fence.value));
            let elapsed_ms = now() - fence.started_at;
            TELEMETRY.with(|telemetry| {
                let mut telemetry = telemetry.borrow_mut();
                telemetry.outstanding_upload_bytes = telemetry
                    .outstanding_upload_bytes
                    .saturating_sub(fence.bytes as u64);
                telemetry.upload_fence_samples_ms.push_back(elapsed_ms);
                if telemetry.upload_fence_samples_ms.len() > MAX_TELEMETRY_FRAMES {
                    telemetry.upload_fence_samples_ms.pop_front();
                }
            });
        }
    }

    fn track_upload_fence(&mut self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let Some(value) = self.gl.fence_sync(Gl::SYNC_GPU_COMMANDS_COMPLETE, 0) else {
            return;
        };
        self.gl.flush();
        self.pending_upload_fences.push_back(PendingUploadFence {
            value,
            started_at: now(),
            bytes,
        });
        TELEMETRY.with(|telemetry| {
            let mut telemetry = telemetry.borrow_mut();
            telemetry.outstanding_upload_bytes = telemetry
                .outstanding_upload_bytes
                .saturating_add(bytes as u64);
        });
    }

    /// Upload every control grid referenced by a retained scene. Grids are a few kilobytes and
    /// change only on knot edits, so this is the whole cost of an interactive edit.
    fn ensure_warp_fields(&mut self) -> Result<(), String> {
        let missing = self
            .panes
            .values()
            .flat_map(|pane| pane.scene.iter())
            .filter_map(|tile| tile.warp.as_ref())
            .filter_map(|spec| warp_gl::field_of(spec))
            .filter(|field| !self.warp_fields.contains_key(&field.key))
            .cloned()
            .collect::<Vec<_>>();
        for field in missing {
            if self.warp_fields.contains_key(&field.key) {
                continue;
            }
            let resident = warp_gl::upload_field(&self.gl, &field, self.max_3d_texture_size)?;
            TELEMETRY.with(|value| {
                let mut value = value.borrow_mut();
                value.warp_field_uploads += 1;
                value.upload_bytes = value.upload_bytes.saturating_add(resident.bytes as u64);
            });
            self.warp_fields.insert(field.key.clone(), resident);
            self.warp_generation = self.warp_generation.wrapping_add(1);
        }
        Ok(())
    }

    fn render(
        &mut self,
        layout_cpu_ms: f64,
        upload_cpu_ms: f64,
        input_to_present_ms: Option<f64>,
    ) -> Result<(), String> {
        let started = now();
        // A released preview that no pane picked up within 10 s (its scene never changed) ends.
        if let Some(preview) = LAYER_PREVIEW.with(|value| value.borrow().clone()) {
            if preview.released_at.is_some_and(|at| started - at > 10_000.0) {
                set_layer_preview(None);
            }
        }
        let preview_generation = LAYER_PREVIEW_GENERATION.with(Cell::get);
        if preview_generation != self.preview_generation {
            self.preview_generation = preview_generation;
            // Only panes that show the previewed layer change.
            let layers = LAYER_PREVIEW.with(|value| value.borrow().clone()).map(|preview| preview.layer_ids);
            for (surface, pane) in self.panes.iter_mut() {
                if layers.as_ref().is_none_or(|layers| pane.scene.iter().any(|tile| layers.contains(&tile.layer_id))) {
                    pane.draw_plan_dirty = true;
                    self.dirty_panes.insert(*surface);
                }
            }
        }
        let selected_generation = SELECTED_GENERATION.with(Cell::get);
        if selected_generation != self.selected_generation {
            self.selected_generation = selected_generation;
            let surfaces = self.panes.keys().copied().collect::<Vec<_>>();
            self.dirty_panes.extend(surfaces);
        }
        let gpu_query = self
            .gpu_timer_supported
            .then(|| self.gl.create_query())
            .flatten();
        if let Some(query) = gpu_query.as_ref() {
            self.gl.begin_query(0x88bf, query);
        }
        // The published layout is the drawing extent of every laid-out pane. Scene installs,
        // staged-scene promotions and camera updates carry the controller's measured pane size,
        // which can differ from the layout rectangle by a pixel; a frame drawn right after such an
        // update (a promotion happens after this frame's layout) was scaled differently from every
        // later frame, so the same scene changed when merely redrawn (e.g. after a relayout).
        for pane in self.panes.values_mut() {
            let [_, _, pane_width, pane_height] = pane.rect;
            if pane_width > 0 && pane_height > 0 {
                pane.extent = [pane_width as u32, pane_height as u32];
            }
        }
        let [width, height] = self.extent;
        self.gl.viewport(0, 0, width as i32, height as i32);
        let full_redraw = self.full_redraw;
        if full_redraw {
            self.gl.disable(Gl::SCISSOR_TEST);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(Gl::COLOR_BUFFER_BIT);
        }
        self.gl.enable(Gl::SCISSOR_TEST);
        self.gl.clear_color(0.0, 0.0, 0.0, 1.0);
        self.gl.enable(Gl::BLEND);
        self.gl.blend_equation(Gl::FUNC_ADD);
        self.gl.blend_func(Gl::ONE, Gl::ONE_MINUS_SRC_ALPHA);
        let mut tile_count = 0usize;
        let mut instanced_draw_calls = 0_u64;
        let mut max_instances_per_draw = 0usize;
        let mut texture_hits = 0_u64;
        let mut texture_misses = 0_u64;
        let mut overlay_stats = OverlayDrawStats::default();
        let mut redrawn_panes = Vec::new();
        let mut warp_draws = 0_u64;
        // Field residency only changes with scenes; scanning every warp tile per frame hashed
        // each field key on every camera move.
        if self
            .panes
            .values()
            .any(|pane| pane.warp_plan.is_none() || pane.draw_plan_dirty)
        {
            self.ensure_warp_fields()?;
        }
        let dirty_draw_plans = self
            .panes
            .iter()
            .filter_map(|(surface, pane)| pane.draw_plan_dirty.then_some(*surface))
            .collect::<Vec<_>>();
        for surface in dirty_draw_plans {
            if let Some(pane) = self.panes.get_mut(&surface) {
                if let Some(plan) = pane.warp_plan.take() {
                    plan.delete(&self.gl);
                }
                for batch in pane.draw_batches.drain(..) {
                    self.gl.delete_buffer(Some(&batch.buffer));
                    self.gl.delete_vertex_array(Some(&batch.vertex_array));
                }
            }
            let required = self
                .panes
                .get(&surface)
                .map_or(0, |pane| pane.scene.len().saturating_mul(11 * 4));
            self.admit_auxiliary_bytes(required)?;
            let pane = self
                .panes
                .get_mut(&surface)
                .expect("dirty pane remains present");
            pane.draw_batches = build_draw_batches(&self.gl, &previewed_scene(pane), &self.textures)?;
            pane.draw_plan_dirty = false;
        }
        self.record_gpu_high_water();
        let generation = self.warp_generation;
        let mut displacement_target = self.displacement_target.take();
        let mut prepass_draws = 0_u64;
        let mut prepass_failed: Option<String> = None;
        for (surface, pane) in self.panes.iter_mut() {
            if !full_redraw && !self.dirty_panes.contains(surface) {
                continue;
            }
            if pane.warp_plan.as_ref().is_some_and(|plan| plan.generation == generation) {
                continue;
            }
            if let Some(plan) = pane.warp_plan.take() {
                plan.delete(&self.gl);
            }
            let items = pane
                .scene
                .iter()
                .enumerate()
                .filter_map(|(index, tile)| {
                    let spec = tile.warp.as_deref()?;
                    let volume = self.volumes.get(&tile.key)?;
                    let bank = self.warp_banks.get(&volume.bank)?;
                    let field = warp_gl::field_key(spec)
                        .and_then(|key| self.warp_fields.get(key))
                        .cloned();
                    Some(WarpPlanItem {
                        tile: index,
                        bank: volume.bank,
                        bank_texture: bank.texture.clone(),
                        class: bank.class,
                        slot: volume.slot,
                        field,
                    })
                })
                .collect::<Vec<_>>();
            // One instanced batch per run of items sharing a layer (field, mapping, style)
            // and a bank.
            let batch_key = |item: &WarpPlanItem| {
                let tile = &pane.scene[item.tile];
                let spec = tile.warp.as_deref().expect("warp item");
                let mut key = Vec::with_capacity(32);
                key.push(item.bank);
                key.push(spec.field.as_ref().map_or(0, |field| std::sync::Arc::as_ptr(field) as u64));
                for value in spec.phys_origin.iter().chain(&spec.phys_h).chain(&spec.phys_v).chain(&spec.vox_offset).chain(spec.vox_linear.iter().flatten()) {
                    key.push(value.to_bits());
                }
                key.extend(tile.window.iter().chain(&tile.color).map(|value| u64::from(value.to_bits())));
                key.push(u64::from(tile.opacity.to_bits()));
                key.push(u64::from(tile.inverted));
                key.push(u64::from(spec.magnitude_um.to_bits()));
                key
            };
            let mut batches = Vec::new();
            let mut start = 0;
            while start < items.len() {
                let key = batch_key(&items[start]);
                let mut end = start + 1;
                while end < items.len() && batch_key(&items[end]) == key {
                    end += 1;
                }
                let frames = items[start..end]
                    .iter()
                    .map(|item| pane.scene[item.tile].world_frame)
                    .collect::<Vec<_>>();
                let boxes = items[start..end]
                    .iter()
                    .map(|item| {
                        let origin = pane.scene[item.tile].warp.as_deref().expect("warp item").box_origin;
                        [origin[0] as i32, origin[1] as i32, origin[2] as i32, item.slot as i32]
                    })
                    .collect::<Vec<_>>();
                match warp_gl::WarpBatch::new(&self.gl, &frames, &boxes) {
                    Ok(batch) => batches.push(PaneWarpBatch { first: start, batch }),
                    Err(message) => web_sys::console::warn_1(&JsValue::from_str(&message)),
                }
                start = end;
            }
            pane.warp_plan = Some(WarpPlan { generation, items, batches });
        }
        for (surface, pane) in &self.panes {
            if !full_redraw && !self.dirty_panes.contains(surface) {
                continue;
            }
            let [left, top, pane_width, pane_height] = pane.rect;
            if pane_width <= 0 || pane_height <= 0 {
                continue;
            }
            let gl_top = height as i32 - top - pane_height;
            self.gl.viewport(left, gl_top, pane_width, pane_height);
            self.gl.scissor(left, gl_top, pane_width, pane_height);
            self.gl.clear(Gl::COLOR_BUFFER_BIT);
            self.gl.active_texture(Gl::TEXTURE0);
            // The retained plan contains exactly the resident scene entries. Derive cache
            // telemetry from it instead of re-hashing every (often string-bearing) texture key
            // on every camera frame.
            let resident_tiles = pane
                .draw_batches
                .iter()
                .map(|batch| batch.instances as usize)
                .sum::<usize>();
            let resident_warps = pane.warp_plan.as_ref().map_or(0, |plan| plan.items.len());
            texture_misses += pane
                .scene
                .len()
                .saturating_sub(resident_tiles + resident_warps) as u64;
            tile_count += pane.scene.len();
            redrawn_panes.push(RedrawnPaneTelemetry {
                pane: surface.diagnostic_name(),
                tiles: pane.scene.len(),
                batches: pane.draw_batches.len(),
            });
            let mut active_program = None;
            let mut active_bank = None;
            let mut active_style_group = None;
            for batch in &pane.draw_batches {
                let count = batch.instances as usize;
                let tile = &pane.scene[batch.style_index];
                let bank_id = batch.bank;
                texture_hits += count as u64;
                let program = match tile.kind {
                    TextureKind::Float => &self.float_program,
                    TextureKind::Uint => &self.uint_program,
                    TextureKind::Label => &self.label_program,
                };
                if active_program != Some(tile.kind) {
                    self.gl.use_program(Some(&program.value));
                    self.gl.uniform2f(
                        program.viewport.as_ref(),
                        pane.extent[0] as f32,
                        pane.extent[1] as f32,
                    );
                    let camera = pane.camera.unwrap_or([0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
                    self.gl.uniform_matrix3x2fv_with_f32_array(
                        program.camera_frame.as_ref(),
                        false,
                        &camera,
                    );
                    active_program = Some(tile.kind);
                }
                if active_bank != Some(bank_id) {
                    let bank = self
                        .texture_banks
                        .get(&bank_id)
                        .expect("resident bank exists");
                    self.gl
                        .bind_texture(Gl::TEXTURE_2D_ARRAY, Some(&bank.value));
                    active_bank = Some(bank_id);
                }
                self.gl.bind_vertex_array(Some(&batch.vertex_array));
                if tile.kind == TextureKind::Label && active_style_group != Some(batch.style_group)
                {
                    let Some(presentation_key) = tile.label_presentation.as_ref() else {
                        continue;
                    };
                    let Some(presentation) = self.label_presentations.get(presentation_key) else {
                        continue;
                    };
                    self.gl.uniform1f(program.opacity.as_ref(), tile.opacity * preview_opacity(pane, tile.layer_id));
                    self.gl.active_texture(Gl::TEXTURE1);
                    self.gl
                        .bind_texture(Gl::TEXTURE_2D, Some(&presentation.value));
                    self.gl.uniform1i(program.label_presentation.as_ref(), 1);
                    self.gl.uniform2i(
                        program.presentation_size.as_ref(),
                        presentation.size[0],
                        presentation.size[1],
                    );
                    self.gl
                        .uniform1i(program.presentation_count.as_ref(), presentation.count);
                    self.gl
                        .uniform1i(program.isolate.as_ref(), i32::from(presentation.isolate));
                    self.gl.active_texture(Gl::TEXTURE0);
                    self.gl
                        .uniform1i(program.outline.as_ref(), i32::from(tile.outline));
                } else if tile.kind != TextureKind::Label
                    && active_style_group != Some(batch.style_group)
                {
                    self.gl.uniform2f(
                        program.window_range.as_ref(),
                        tile.window[0],
                        tile.window[1],
                    );
                    self.gl.uniform3f(
                        program.channel_color.as_ref(),
                        tile.color[0],
                        tile.color[1],
                        tile.color[2],
                    );
                    self.gl.uniform1f(program.opacity.as_ref(), tile.opacity * preview_opacity(pane, tile.layer_id));
                    self.gl
                        .uniform1i(program.inverted.as_ref(), i32::from(tile.inverted));
                    let highlighted = SELECTED_LAYERS.with(|selected| selected.borrow().contains(&tile.layer_id));
                    self.gl
                        .uniform1i(program.highlight.as_ref(), i32::from(highlighted));
                }
                active_style_group = Some(batch.style_group);
                self.gl
                    .draw_arrays_instanced(Gl::TRIANGLE_STRIP, 0, 4, batch.instances);
                instanced_draw_calls += 1;
                max_instances_per_draw = max_instances_per_draw.max(count);
            }
            self.gl.bind_vertex_array(None);
            if let Some(camera) = pane.camera {
                let mut warp_state = warp_gl::WarpDrawState::default();
                let gl_viewport = [left, gl_top, pane_width, pane_height];
                let empty_plan = WarpPlan { generation: 0, items: Vec::new(), batches: Vec::new() };
                let plan = pane.warp_plan.as_ref().unwrap_or(&empty_plan);
                // A layer group: one displacement field with one pane mapping.
                let group_of = |batch: &PaneWarpBatch| -> Option<(usize, [u64; 9])> {
                    let item = &plan.items[batch.first];
                    item.field.as_ref()?;
                    let spec = pane.scene[item.tile].warp.as_deref()?;
                    let values = spec.field.as_ref()?;
                    let mut mapping = [0_u64; 9];
                    for d in 0..3 {
                        mapping[d] = spec.phys_origin[d].to_bits();
                        mapping[3 + d] = spec.phys_h[d].to_bits();
                        mapping[6 + d] = spec.phys_v[d].to_bits();
                    }
                    Some((std::sync::Arc::as_ptr(values) as usize, mapping))
                };
                // Evaluate every displaced layer's B-spline once per pane pixel, all in one
                // offscreen binding, before any box draws (the boxes then sample it).
                let mut groups: Vec<((usize, [u64; 9]), usize)> = Vec::new();
                if self.displacement_prepass {
                    for (index, batch) in plan.batches.iter().enumerate() {
                        if let Some(group) = group_of(batch) {
                            if !groups.iter().any(|(known, _)| *known == group) {
                                groups.push((group, index));
                            }
                        }
                    }
                }
                let frame = warp_gl::pane_world_frame(camera, pane.extent);
                let mut prepassed = false;
                if let (false, Some(frame)) = (groups.is_empty(), frame) {
                    match warp_gl::DisplacementTarget::ensure(
                        &self.gl,
                        displacement_target.take(),
                        [pane_width, pane_height],
                        groups.len() as i32,
                    ) {
                        Ok(target) => {
                            target.begin(&self.gl, [pane_width, pane_height]);
                            for (layer, (_, index)) in groups.iter().enumerate() {
                                let batch = &plan.batches[*index];
                                let item = &plan.items[batch.first];
                                let tile = &pane.scene[item.tile];
                                let spec = tile.warp.as_deref().expect("warp item");
                                target.layer(&self.gl, layer as i32);
                                warp_gl::draw(
                                    &self.gl,
                                    &self.warp_programs,
                                    &mut warp_state,
                                    &item.bank_texture,
                                    item.class.format.float(),
                                    item.class.size,
                                    item.field.as_ref(),
                                    warp_gl::WarpDraw {
                                        spec,
                                        window: tile.window,
                                        color: tile.color,
                                        opacity: tile.opacity,
                                        inverted: tile.inverted,
                                    },
                                    warp_gl::WarpInstances::Single { frame, box_slot: [0; 4] },
                                    camera,
                                    pane.extent,
                                    [0, 0, pane_width, pane_height],
                                    warp_gl::WarpMode::Prepass,
                                );
                                prepass_draws += 1;
                            }
                            target.end(&self.gl, gl_viewport);
                            displacement_target = Some(target);
                            prepassed = true;
                        }
                        Err(message) => prepass_failed = Some(message),
                    }
                }
                for batch in &plan.batches {
                    let item = &plan.items[batch.first];
                    let tile = &pane.scene[item.tile];
                    let Some(spec) = tile.warp.as_deref() else {
                        continue;
                    };
                    let field = item.field.as_ref();
                    let float = item.class.format.float();
                    let style = warp_gl::WarpDraw {
                        spec,
                        window: tile.window,
                        color: tile.color,
                        opacity: tile.opacity,
                        inverted: tile.inverted,
                    };
                    let mode = match group_of(batch).filter(|_| prepassed) {
                        Some(group) => groups
                            .iter()
                            .position(|(known, _)| *known == group)
                            .map_or(warp_gl::WarpMode::Direct, |layer| warp_gl::WarpMode::Sampled(layer as i32)),
                        None => warp_gl::WarpMode::Direct,
                    };
                    warp_gl::draw(
                        &self.gl,
                        &self.warp_programs,
                        &mut warp_state,
                        &item.bank_texture,
                        float,
                        item.class.size,
                        field,
                        style,
                        warp_gl::WarpInstances::Batch(&batch.batch),
                        camera,
                        pane.extent,
                        gl_viewport,
                        mode,
                    );
                    warp_draws += 1;
                }
                warp_gl::finish(&self.gl, &warp_state);
            }
            for overlay in pane.overlays.values() {
                let Some(camera) = pane.camera else {
                    break;
                };
                let stats = overlay.draw(&self.gl, &self.overlay_programs, camera, pane.extent);
                overlay_stats.draw_calls =
                    overlay_stats.draw_calls.saturating_add(stats.draw_calls);
                overlay_stats.primitives =
                    overlay_stats.primitives.saturating_add(stats.primitives);
                overlay_stats.points = overlay_stats.points.saturating_add(stats.points);
                overlay_stats.segments = overlay_stats.segments.saturating_add(stats.segments);
            }
        }
        self.gl.disable(Gl::SCISSOR_TEST);
        self.displacement_target = displacement_target;
        if let Some(message) = prepass_failed {
            // Fall back to per-fragment evaluation for the rest of this context.
            web_sys::console::warn_1(&JsValue::from_str(&format!(
                "displacement pre-pass disabled: {message}"
            )));
            self.displacement_prepass = false;
        }
        TELEMETRY.with(|value| {
            let mut value = value.borrow_mut();
            value.warp_prepass_draws = value.warp_prepass_draws.saturating_add(prepass_draws);
        });
        self.dirty_panes.clear();
        self.full_redraw = false;
        if gpu_query.is_some() {
            self.gl.end_query(0x88bf);
        }
        if let Some(query) = gpu_query {
            self.pending_gpu_queries.push_back(query);
        }
        let finished = now();
        let gap = self.last_draw_at.map(|previous| finished - previous);
        self.last_draw_at = Some(finished);
        let mut presented_scenes = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.rect[2] > 0 && pane.rect[3] > 0)
            .map(|(surface, pane)| PresentedSceneTelemetry {
                pane: surface.diagnostic_name(),
                semantic: pane.semantic.clone(),
                camera: pane.camera,
                rect: pane.rect,
                warp_tiles: pane.scene.iter().filter(|tile| tile.warp.is_some()).count(),
            })
            .collect::<Vec<_>>();
        presented_scenes.sort_by(|left, right| left.pane.cmp(&right.pane));
        let label_presentation_bytes = self.label_presentation_bytes();
        let overlay_bytes = self.overlay_bytes();
        let instance_bytes = self.instance_bytes();
        let gpu_bytes = self
            .texture_bytes
            .saturating_add(label_presentation_bytes)
            .saturating_add(overlay_bytes)
            .saturating_add(instance_bytes);
        TELEMETRY.with(|value| {
            let mut value = value.borrow_mut();
            value.draws += 1;
            value.texture_hits = value.texture_hits.saturating_add(texture_hits);
            value.texture_misses = value.texture_misses.saturating_add(texture_misses);
            value.tiles_submitted = value.tiles_submitted.saturating_add(tile_count as u64);
            value.instanced_draw_calls = value
                .instanced_draw_calls
                .saturating_add(instanced_draw_calls);
            value.instances_submitted = value.instances_submitted.saturating_add(tile_count as u64);
            value.max_instances_per_draw = value.max_instances_per_draw.max(max_instances_per_draw);
            value.overlay_draw_calls = value
                .overlay_draw_calls
                .saturating_add(overlay_stats.draw_calls);
            value.warp_draw_calls = value.warp_draw_calls.saturating_add(warp_draws);
            value.overlay_primitives = value
                .overlay_primitives
                .saturating_add(overlay_stats.primitives);
            value.overlay_points = value.overlay_points.saturating_add(overlay_stats.points);
            value.overlay_segments = value
                .overlay_segments
                .saturating_add(overlay_stats.segments);
            value.frames.push_back(FrameTelemetry {
                gap_ms: gap,
                submit_cpu_ms: finished - started,
                layout_cpu_ms,
                upload_cpu_ms,
                input_to_present_ms,
                width,
                height,
                tiles: tile_count,
                textures: self.textures.len() + self.volumes.len(),
                texture_bytes: self.texture_bytes,
                label_presentation_bytes,
                overlay_bytes,
                gpu_bytes,
                full_redraw,
                redrawn_panes,
                presented_scenes,
            });
            if value.frames.len() > MAX_TELEMETRY_FRAMES {
                value.frames.pop_front();
            }
        });
        Ok(())
    }
}

/// Recover the plane-voxel-to-screen camera from a tile's immutable world frame and its admitted
/// screen frame. Initial scenes therefore give retained overlays the exact camera before the
/// first gesture; later camera commands replace it directly.
fn camera_from_tile(tile: &RawPlaneTile) -> Option<[f32; 6]> {
    let world = tile.world_frame;
    let screen = tile.screen_frame.map(f64::from);
    let determinant = world[2] * world[5] - world[3] * world[4];
    if !determinant.is_finite() || determinant.abs() <= 1.0e-12 {
        return None;
    }
    let x_column = [
        (screen[2] * world[5] - screen[4] * world[3]) / determinant,
        (screen[3] * world[5] - screen[5] * world[3]) / determinant,
    ];
    let y_column = [
        (-screen[2] * world[4] + screen[4] * world[2]) / determinant,
        (-screen[3] * world[4] + screen[5] * world[2]) / determinant,
    ];
    let camera = [
        screen[0] - x_column[0] * world[0] - y_column[0] * world[1],
        screen[1] - x_column[1] * world[0] - y_column[1] * world[1],
        x_column[0],
        x_column[1],
        y_column[0],
        y_column[1],
    ];
    camera
        .iter()
        .all(|value| value.is_finite())
        .then(|| camera.map(|value| value as f32))
}

fn batch_style_key(tile: &RetainedTile) -> BatchStyleKey {
    match tile.kind {
        TextureKind::Float | TextureKind::Uint => BatchStyleKey::Source {
            source: match &tile.key {
                RawTextureKey::Source { chunk, .. } => chunk.source_identity().clone(),
                RawTextureKey::Label { .. } => unreachable!("source tile has source identity"),
            },
            level: match &tile.key {
                RawTextureKey::Source { chunk, .. } => chunk.level(),
                RawTextureKey::Label { .. } => unreachable!("source tile has source level"),
            },
            source_index: match &tile.key {
                RawTextureKey::Source { chunk, .. } => chunk.source_index(),
                RawTextureKey::Label { .. } => unreachable!("source tile has source index"),
            },
            kind: tile.kind,
            window: tile.window.map(f32::to_bits),
            color: tile.color.map(f32::to_bits),
            opacity: tile.opacity.to_bits(),
            inverted: tile.inverted,
        },
        TextureKind::Label => BatchStyleKey::Label {
            label: match &tile.key {
                RawTextureKey::Label { tile } => tile.label.clone(),
                RawTextureKey::Source { .. } => unreachable!("label tile has label identity"),
            },
            level: match &tile.key {
                RawTextureKey::Label { tile } => tile.level,
                RawTextureKey::Source { .. } => unreachable!("label tile has label level"),
            },
            content_revision: match &tile.key {
                RawTextureKey::Label { tile } => tile.content_revision.clone(),
                RawTextureKey::Source { .. } => unreachable!("label tile has content revision"),
            },
            presentation: tile.label_presentation.clone(),
            opacity: tile.opacity.to_bits(),
            outline: tile.outline,
        },
    }
}

fn build_draw_batches(
    gl: &Gl,
    scene: &[RetainedTile],
    textures: &KeyMap<ResidentTexture>,
) -> Result<Vec<RetainedDrawBatch>, String> {
    // One style key per tile, then tiles grouped by (style, bank) in first-appearance order.
    // Comparing every tile's freshly built key against every style was quadratic and cloned the
    // source identity strings each time: ~70 s of a 23-instance view load.
    let mut style_groups = HashMap::<BatchStyleKey, usize>::new();
    // Per style group: banks in first-appearance order with their tile indices in scene order.
    let mut groups = Vec::<Vec<(u64, Vec<usize>)>>::new();
    for (index, tile) in scene.iter().enumerate() {
        let next = style_groups.len();
        let group = *style_groups.entry(batch_style_key(tile)).or_insert(next);
        if group == groups.len() {
            groups.push(Vec::new());
        }
        let Some(resident) = textures.get(&tile.key) else {
            continue;
        };
        let banks = &mut groups[group];
        match banks.iter_mut().find(|(bank, _)| *bank == resident.bank) {
            Some((_, indices)) => indices.push(index),
            None => banks.push((resident.bank, vec![index])),
        }
    }
    let mut batches = Vec::new();
    for (style_group, banks) in groups.into_iter().enumerate() {
        for (bank, indices) in banks {
            for indices in indices.chunks(MAX_INSTANCES_PER_DRAW) {
                batches.push(upload_draw_batch(
                    gl,
                    scene,
                    textures,
                    bank,
                    style_group,
                    indices,
                )?);
            }
        }
    }
    Ok(batches)
}

fn upload_draw_batch(
    gl: &Gl,
    scene: &[RetainedTile],
    textures: &KeyMap<ResidentTexture>,
    bank: u64,
    style_group: usize,
    indices: &[usize],
) -> Result<RetainedDrawBatch, String> {
    const WORDS_PER_INSTANCE: usize = 11;
    const STRIDE: i32 = (WORDS_PER_INSTANCE * std::mem::size_of::<f32>()) as i32;
    let mut words = Vec::<f32>::with_capacity(indices.len() * WORDS_PER_INSTANCE);
    for index in indices.iter().copied() {
        let tile = &scene[index];
        let resident = textures
            .get(&tile.key)
            .expect("planned texture remains resident");
        words.extend(tile.world_frame.map(|value| value as f32));
        words.extend([
            tile.uv_rect[0] * resident.uv_scale[0],
            tile.uv_rect[1] * resident.uv_scale[1],
            tile.uv_rect[2] * resident.uv_scale[0],
            tile.uv_rect[3] * resident.uv_scale[1],
            resident.layer as f32,
        ]);
    }
    let buffer = gl
        .create_buffer()
        .ok_or_else(|| "WebGL could not allocate a retained tile-instance buffer".to_owned())?;
    let vertex_array = gl
        .create_vertex_array()
        .ok_or_else(|| "WebGL could not allocate a retained tile vertex array".to_owned())?;
    gl.bind_vertex_array(Some(&vertex_array));
    gl.bind_buffer(Gl::ARRAY_BUFFER, Some(&buffer));
    unsafe {
        let view = Float32Array::view(&words);
        gl.buffer_data_with_array_buffer_view(
            Gl::ARRAY_BUFFER,
            view.unchecked_ref(),
            Gl::STATIC_DRAW,
        );
    }
    for (location, size, offset) in [(0, 2, 0), (1, 2, 8), (2, 2, 16), (3, 4, 24), (4, 1, 40)] {
        gl.enable_vertex_attrib_array(location);
        gl.vertex_attrib_pointer_with_i32(location, size, Gl::FLOAT, false, STRIDE, offset);
        gl.vertex_attrib_divisor(location, 1);
    }
    gl.bind_vertex_array(None);
    Ok(RetainedDrawBatch {
        bank,
        style_group,
        style_index: indices[0],
        instances: indices.len() as i32,
        buffer,
        vertex_array,
        bytes: words.len() * std::mem::size_of::<f32>(),
    })
}

fn texture_array_class(tile: &RawPlaneTile) -> TextureArrayClass {
    let kind = match &tile.values {
        RawTextureValues::Source(values) => match values.as_ref() {
            SourceChunkValues::U8(_) => TextureStorageKind::U8,
            SourceChunkValues::U16(_) => TextureStorageKind::U16,
            SourceChunkValues::U32(_) => TextureStorageKind::U32,
            SourceChunkValues::F32(_) => TextureStorageKind::F32,
        },
        RawTextureValues::Label(_) => TextureStorageKind::Label,
    };
    let dimension = |value: u32| {
        if kind == TextureStorageKind::Label {
            value.max(1)
        } else {
            (value.saturating_add(127) / 128 * 128).max(1)
        }
    };
    TextureArrayClass {
        kind,
        width: dimension(tile.width),
        height: dimension(tile.height),
    }
}

fn texture_bytes(tile: &RawPlaneTile) -> usize {
    let bytes_per_pixel = match &tile.values {
        RawTextureValues::Source(values) => match values.as_ref() {
            SourceChunkValues::U8(_) => 1,
            SourceChunkValues::U16(_) => 2,
            SourceChunkValues::U32(_) | SourceChunkValues::F32(_) => 4,
        },
        RawTextureValues::Label(_) => 8,
    };
    tile.width as usize * tile.height as usize * bytes_per_pixel
}

impl Program {
    fn new(gl: &Gl, fragment_source: &str, label: bool) -> Result<Self, String> {
        let vertex = compile_shader(gl, Gl::VERTEX_SHADER, VERTEX_SHADER)?;
        let fragment = compile_shader(gl, Gl::FRAGMENT_SHADER, fragment_source)?;
        let value = gl
            .create_program()
            .ok_or_else(|| "WebGL could not allocate a shader program".to_owned())?;
        gl.attach_shader(&value, &vertex);
        gl.attach_shader(&value, &fragment);
        gl.link_program(&value);
        if !gl
            .get_program_parameter(&value, Gl::LINK_STATUS)
            .as_bool()
            .unwrap_or(false)
        {
            return Err(gl
                .get_program_info_log(&value)
                .unwrap_or_else(|| "WebGL program link failed".to_owned()));
        }
        gl.delete_shader(Some(&vertex));
        gl.delete_shader(Some(&fragment));
        let uniform = |name| gl.get_uniform_location(&value, name);
        Ok(Self {
            camera_frame: uniform("cameraFrame"),
            viewport: uniform("viewport"),
            window_range: (!label).then(|| uniform("windowRange")).flatten(),
            channel_color: (!label).then(|| uniform("channelColor")).flatten(),
            opacity: uniform("opacity"),
            inverted: (!label).then(|| uniform("inverted")).flatten(),
            highlight: (!label).then(|| uniform("highlight")).flatten(),
            outline: label.then(|| uniform("outline")).flatten(),
            label_presentation: label.then(|| uniform("labelPresentation")).flatten(),
            presentation_size: label.then(|| uniform("presentationSize")).flatten(),
            presentation_count: label.then(|| uniform("presentationCount")).flatten(),
            isolate: label.then(|| uniform("isolate")).flatten(),
            value,
        })
    }
}

fn compile_shader(gl: &Gl, kind: u32, source: &str) -> Result<WebGlShader, String> {
    let shader = gl
        .create_shader(kind)
        .ok_or_else(|| "WebGL could not allocate a shader".to_owned())?;
    gl.shader_source(&shader, source);
    gl.compile_shader(&shader);
    if gl
        .get_shader_parameter(&shader, Gl::COMPILE_STATUS)
        .as_bool()
        .unwrap_or(false)
    {
        Ok(shader)
    } else {
        Err(gl
            .get_shader_info_log(&shader)
            .unwrap_or_else(|| "WebGL shader compilation failed".to_owned()))
    }
}

fn now() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map_or(0.0, |performance| performance.now())
}

fn gl_string(gl: &Gl, parameter: u32) -> String {
    gl.get_parameter(parameter)
        .ok()
        .and_then(|value| value.as_string())
        .unwrap_or_default()
}

fn js_error(error: JsValue) -> String {
    error
        .as_string()
        .unwrap_or_else(|| format!("browser graphics error: {error:?}"))
}
