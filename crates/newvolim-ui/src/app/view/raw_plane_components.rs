//! Shared raw-plane view surface.
use super::browser_geometry::physical_size;
use crate::api;
use crate::api::source_chunks_from_le_bytes;
use crate::api::OrthogonalPlane as Plane;
use crate::api::{
    chunks_from_le_bytes, plane_tile_level, raw_plane_channel_enabled, LabelSummary,
    LayerChannelSummary, SceneChunksRequest, SourceChunkValues, SourcePlaneChunksRequest,
    TileDisplayRecipe,
};
use crate::app::application::session::Session;
use crate::app::http_client::{get_route_bytes, post_route, post_route_bytes};
use crate::app::services::http_client::js_error;
use crate::app::services::plane_cache::RawLabelTileKey;
use crate::app::services::plane_cache::{RawLabelTileCache, RawSourcePlanCache};
use crate::app::services::plane_viewport::PlaneViewport;
use crate::dataset_workspace::DatasetTabId;
use crate::lifecycle::CancellationToken;
use crate::plane_loading::{
    PlaneRetryState, RawChunkCache, RawChunkKey, RawChunkRequest, SourcePlanKey,
};
use crate::plane_mapping::PlaneLayerMapping;
use crate::ui_capabilities::{PaneCapability as PanePreset, ToolCapability as AnnotationTool};
use crate::workspace_presentation::PaneId;
use futures::StreamExt;
use leptos::prelude::*;
use newvolim_scene::qupath::{Annotation, Geometry};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use wasm_bindgen::prelude::*;

const CHUNKS_PER_REQUEST: usize = 256;

#[wasm_bindgen]
extern "C" {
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

pub(in crate::app) fn label_supports_plane(shape_xyz: [u32; 3], plane: Plane) -> bool {
    shape_xyz[2] > 1 || plane == Plane::Xy
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneDisplayKey {
    pub(in crate::app) channels: Vec<PlaneChannelDisplayKey>,
    pub(in crate::app) labels: Vec<PlaneLabelDisplayKey>,
    pub(in crate::app) label_content_revision: u64,
    pub(in crate::app) label_presentation_revision: u64,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(in crate::app) struct PlaneChannelDisplayKey {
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
pub(in crate::app) struct PlaneLabelDisplayKey {
    name: String,
    opacity: u32,
    outline: bool,
    isolate: bool,
    selected: Vec<u64>,
    hovered: Vec<u64>,
    color_domain: Option<ngff_label_map::DomainId>,
    identity_generation: Vec<(String, u64)>,
}

#[derive(Clone)]
pub(in crate::app) enum AnnotationHandle {
    Body,
    Vertex(usize, usize),
    Corner([f64; 2]),
}

#[derive(Clone)]
pub(in crate::app) struct AnnotationDrag {
    pub(in crate::app) original: Annotation,
    pub(in crate::app) start: [f64; 2],
    pub(in crate::app) handle: AnnotationHandle,
}

#[derive(Clone)]
enum RawTextureValues {
    Source(Arc<SourceChunkValues>),
    Label(Option<Arc<[u32]>>),
}

#[derive(Clone)]
pub(in crate::app) struct RawPlaneTile {
    key: RawTextureKey,
    values: RawTextureValues,
    width: u32,
    height: u32,
    world_frame: [f64; 6],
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

#[derive(Clone)]
pub(in crate::app) struct RawPlaneState {
    pub(in crate::app) tab_id: DatasetTabId,
    pub(in crate::app) origin: String,
    pub(in crate::app) dataset: String,
    pub(in crate::app) canonical_dataset_id: newvolim_protocol::CanonicalDatasetId,
    pub(in crate::app) publication: newvolim_protocol::PinnedDatasetVersion,
    pub(in crate::app) source_revision: String,
    pub(in crate::app) render_client: newvolim_protocol::RenderClientId,
    pub(in crate::app) label_content_revision: u64,
    pub(in crate::app) label_presentation_revision: u64,
    pub(in crate::app) shape_xyz: [u32; 3],
    pub(in crate::app) pyramid_shapes_xyz: Vec<[u32; 3]>,
    pub(in crate::app) spacing_xyz: [f64; 3],
    pub(in crate::app) layers: Vec<LayerChannelSummary>,
    pub(in crate::app) windows: HashMap<(u64, usize), [f64; 2]>,
    pub(in crate::app) focus: [f64; 3],
    pub(in crate::app) zoom: f64,
    pub(in crate::app) timepoint: u32,
    pub(in crate::app) batch_generation: u64,
    pub(in crate::app) render_stream: newvolim_protocol::RenderStreamId,
    pub(in crate::app) owner_token: Option<CancellationToken>,
    pub(in crate::app) cache: RawChunkCache,
    pub(in crate::app) labels: Vec<RawLabelLayer>,
    pub(in crate::app) label_cache: RawLabelTileCache,
    pub(in crate::app) source_plan_cache: RawSourcePlanCache,
}

#[derive(Clone)]
pub(in crate::app) struct RawLabelLayer {
    pub(in crate::app) summary: LabelSummary,
    pub(in crate::app) opacity: f32,
    pub(in crate::app) outline: bool,
    pub(in crate::app) isolate: bool,
    pub(in crate::app) selected: HashSet<u64>,
    pub(in crate::app) hovered: HashSet<u64>,
    pub(in crate::app) color_domain: Option<ngff_label_map::DomainId>,
    pub(in crate::app) identity_generation: Option<ngff_label_map::Generation>,
}

mod raw_plane_surface;
pub(in crate::app) use raw_plane_surface::RawPlaneSurface;

/// Shared centre-first policy for intensity chunks and label tiles. Payload planning/decoding
/// remains format-specific; batching and concurrency do not.
#[derive(Clone, Copy)]
struct ProgressivePlaneFetchPolicy {
    concurrency: usize,
}

impl ProgressivePlaneFetchPolicy {
    const SHARED: Self = Self { concurrency: 4 };
    fn count(self, available: usize, limit: Option<usize>) -> usize {
        limit.unwrap_or(available).min(available)
    }
}

/// One slice pane as a 2-D camera: the slice image is placed so the session's focus sits at
/// the pane's centre at the pane's zoom; drag pans (moving the focus, hence the other panes'
/// cuts). Wheel zoom defaults to that shared centre and can optionally anchor at the pointer.
/// The crosshair is implicit — the centre — and not drawn.
pub(in crate::app) fn annotation_geometry(
    tool: AnnotationTool,
    points: &[[f64; 2]],
) -> Option<(Geometry, bool)> {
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
        | AnnotationTool::SamCorrectionPick
        | AnnotationTool::LandmarkPlace
        | AnnotationTool::LandmarkSelect
        | AnnotationTool::LandmarkRelocate => None,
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

pub(in crate::app) fn annotation_svg_path(geometry: &Geometry, point_radius: f64) -> String {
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

pub(in crate::app) fn annotation_z_fade(item: &Annotation, z: i32, slab: f64) -> f64 {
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

/// The lineage layout treats the normal Pan tool as a click-or-pan gesture: a stationary click
/// inspects the cell beneath it, while crossing the existing drag threshold pans the XY view.
/// Explicit drawing/editing tools keep ownership of their clicks, and Space remains an
/// unconditional temporary pan modifier.
pub(in crate::app) fn implicitly_inspects_lineage(
    preset: PanePreset,
    plane: Plane,
    tool: AnnotationTool,
    temporary_pan: bool,
) -> bool {
    preset == PanePreset::TwoDLineage
        && plane == Plane::Xy
        && tool == AnnotationTool::Pan
        && !temporary_pan
}

pub(in crate::app) fn selected_handle(
    annotation: &Annotation,
    at: [f64; 2],
    pad: f64,
) -> AnnotationHandle {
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

pub(in crate::app) fn closest_annotation_edge(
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

pub(in crate::app) fn is_rectangle_annotation(annotation: &Annotation) -> bool {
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

pub(in crate::app) fn move_annotation_drag(drag: &AnnotationDrag, at: [f64; 2]) -> Annotation {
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

pub(in crate::app) fn raw_plane_display_key(state: &RawPlaneState) -> PlaneDisplayKey {
    let channels = state
        .layers
        .iter()
        .flat_map(|layer| {
            let placement = layer.canonical_placement();
            layer.channels.iter().map(move |channel| {
                let window = state
                    .windows
                    .get(&(layer.layer_id, channel.source_index))
                    .copied()
                    .unwrap_or([channel.window_start, channel.window_end]);
                PlaneChannelDisplayKey {
                    layer_id: layer.layer_id,
                    instance_id: layer.instance_id.clone(),
                    dataset_id: layer.dataset_id.clone(),
                    publication: layer.publication,
                    source_revision: layer.source_revision.clone(),
                    source_index: channel.source_index,
                    visible: layer.visible,
                    enabled: channel.enabled,
                    color: channel.color_srgb,
                    window: window.map(f64::to_bits),
                    opacity: channel.opacity.to_bits(),
                    inverted: channel.inverted,
                    rotation: placement.rotation_xyzw.map(f64::to_bits),
                    translation: placement.translation_xyz.map(f64::to_bits),
                }
            })
        })
        .collect();
    let labels = state
        .labels
        .iter()
        .map(|layer| {
            let mut selected = layer.selected.iter().copied().collect::<Vec<_>>();
            selected.sort_unstable();
            let mut hovered = layer.hovered.iter().copied().collect::<Vec<_>>();
            hovered.sort_unstable();
            PlaneLabelDisplayKey {
                name: layer.summary.name.clone(),
                opacity: layer.opacity.to_bits(),
                outline: layer.outline,
                isolate: layer.isolate,
                selected,
                hovered,
                color_domain: layer.color_domain.clone(),
                identity_generation: layer
                    .identity_generation
                    .as_ref()
                    .map(|generation| {
                        generation
                            .0
                            .iter()
                            .map(|part| (part.relation.clone(), part.revision))
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect::<Vec<_>>();
    PlaneDisplayKey {
        channels,
        labels,
        label_content_revision: state.label_content_revision,
        label_presentation_revision: state.label_presentation_revision,
    }
}

#[component]
pub(in crate::app) fn RawPlaneCanvas(
    plane: Plane,
    cut: Signal<u32>,
    pane_id: PaneId,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let source = Signal::derive_local(move || {
        // This is the semantic render input. Presentation/fetch lifecycle is owned by the shared
        // RawPlaneSurface used by both the main and analysis viewers.
        let dataset = session.dataset.get()?;
        let shape_xyz = session.resources.workspace().voxel_shape.get()?;
        let current_label_layers = session.resources.features().label_layers().get();
        let current_hovered_labels = session.resources.features().hovered_labels().get();
        let _ = session.layout_tick.get();
        let batch_generation = session.resources.runtime().tile_generation().get();
        let workspace_identity = session.resources.workspace().identity.get()?;
        let owner = session.resources.with_tabs(|owners| owners.current());
        let (cache, label_cache, source_plan_cache) = session
            .resources
            .dataset_caches_or_create(owner.id.authority.clone());
        let render_stream =
            newvolim_protocol::RenderStreamId::workspace_pane(workspace_identity.token, pane_id.0);
        Some((
            RawPlaneState {
                tab_id: owner.id.clone(),
                origin: session.origin.get(),
                dataset,
                canonical_dataset_id: owner.id.authority.dataset_id.clone(),
                publication: workspace_identity.publication,
                source_revision: session.resources.workspace().source_revision.get(),
                render_client: owner.render_client()?,
                label_content_revision: session
                    .resources
                    .features()
                    .label_content_revision()
                    .get()
                    .value(),
                label_presentation_revision: session
                    .resources
                    .features()
                    .label_presentation_revision()
                    .get()
                    .0,
                shape_xyz,
                pyramid_shapes_xyz: session.resources.workspace().pyramid_shapes_xyz.get(),
                spacing_xyz: session.resources.workspace().voxel_spacing.get(),
                layers: session.resources.workspace().layers.get(),
                windows: session.resources.workspace().slice_windows.get(),
                focus: session.resources.workspace().focus.get(),
                zoom: *session.resources.workspace().zoom_2d.get().get(plane),
                timepoint: session.resources.workspace().timepoint.get(),
                batch_generation,
                render_stream,
                owner_token: session
                    .resources
                    .with_tabs(|owners| owners.active().map(|owner| owner.request_token())),
                cache,
                labels: current_label_layers
                    .into_iter()
                    .filter(|layer| {
                        layer.visible && label_supports_plane(layer.summary.shape_xyz, plane)
                    })
                    .map(|layer| RawLabelLayer {
                        identity_generation: Session::identity_generation(&layer).cloned(),
                        selected: layer.selections().map(|value| value.id).collect(),
                        hovered: current_hovered_labels
                            .iter()
                            .filter(|(name, _)| name == &layer.summary.name && layer.hover_outline)
                            .map(|(_, value)| value.id)
                            .filter(|id| *id != 0)
                            .collect(),
                        summary: layer.summary.clone(),
                        opacity: layer.opacity as f32,
                        outline: layer.outline,
                        isolate: layer.isolate,
                        color_domain: layer.color_domain.clone(),
                    })
                    .collect(),
                label_cache,
                source_plan_cache,
            },
            cut.get(),
        ))
    });
    view! { <RawPlaneSurface plane=plane source=source/> }
}

/// Until every preferred-level source chunk is ready, retain the previous complete intensity
/// image underneath the native tiles that have arrived. Labels are emitted only from the current
/// build so their alpha is never applied twice.
pub(in crate::app) fn progressive_raw_plane_tiles(
    fallback: Option<&[RawPlaneTile]>,
    preferred: &[RawPlaneTile],
    complete: bool,
) -> Vec<RawPlaneTile> {
    if complete || fallback.is_none() {
        return preferred.to_vec();
    }
    let mut output = fallback
        .unwrap()
        .iter()
        .filter(|tile| !matches!(tile.values, RawTextureValues::Label(_)))
        .cloned()
        .collect::<Vec<_>>();
    output.extend_from_slice(preferred);
    output
}

pub(in crate::app) fn present_raw_plane_tiles(
    canvas: &web_sys::HtmlCanvasElement,
    width: u32,
    height: u32,
    tiles: &[RawPlaneTile],
    upload: bool,
) -> Result<(), String> {
    let js_tiles = js_sys::Array::new();
    for tile in tiles {
        let webgl_key = tile.key.webgl_key();
        let object = js_sys::Object::new();
        let set = |name: &str, value: &JsValue| {
            js_sys::Reflect::set(&object, &JsValue::from_str(name), value)
                .expect("plain WebGL tile property is writable");
        };
        set("key", &JsValue::from_str(&webgl_key));
        let needs_upload = upload && !plane_webgl_has_texture(canvas, &webgl_key);
        match &tile.values {
            RawTextureValues::Source(values) => match values.as_ref() {
                SourceChunkValues::U8(values) => {
                    set("kind", &JsValue::from_str("intensity-u8"));
                    if needs_upload {
                        set("data", &js_sys::Uint8Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::U16(values) => {
                    set("kind", &JsValue::from_str("intensity-u16"));
                    if needs_upload {
                        set("data", &js_sys::Uint16Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::U32(values) => {
                    set("kind", &JsValue::from_str("intensity-u32"));
                    if needs_upload {
                        set("data", &js_sys::Uint32Array::from(values.as_slice()).into());
                    }
                }
                SourceChunkValues::F32(values) => {
                    set("kind", &JsValue::from_str("intensity-float"));
                    if needs_upload {
                        set(
                            "data",
                            &js_sys::Float32Array::from(values.as_slice()).into(),
                        );
                    }
                }
            },
            RawTextureValues::Label(values) => {
                set("kind", &JsValue::from_str("label"));
                if needs_upload {
                    if let Some(values) = values {
                        set("data", &js_sys::Uint32Array::from(values.as_ref()).into());
                    }
                }
            }
        }
        set("width", &JsValue::from_f64(f64::from(tile.width)));
        set("height", &JsValue::from_f64(f64::from(tile.height)));
        for (name, value) in ["originX", "originY", "uX", "uY", "vX", "vY"]
            .into_iter()
            .zip(tile.screen_frame)
        {
            set(name, &JsValue::from_f64(f64::from(value)));
        }
        set("black", &JsValue::from_f64(f64::from(tile.window[0])));
        set("white", &JsValue::from_f64(f64::from(tile.window[1])));
        for (name, value) in ["red", "green", "blue"].into_iter().zip(tile.color) {
            set(name, &JsValue::from_f64(f64::from(value)));
        }
        set("opacity", &JsValue::from_f64(f64::from(tile.opacity)));
        set("inverted", &JsValue::from_bool(tile.inverted));
        set("outline", &JsValue::from_bool(tile.outline));
        set(
            "uvRect",
            &js_sys::Float32Array::from(tile.uv_rect.as_slice()).into(),
        );
        js_tiles.push(&object);
    }
    plane_webgl_draw(canvas, width, height, js_tiles)
        .map(|_| ())
        .map_err(js_error)
}

pub(in crate::app) fn reproject_raw_plane_tiles(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    pane_size: [u32; 2],
    tiles: &mut [RawPlaneTile],
) {
    let Some(viewport) = PlaneViewport::new(
        plane,
        cut,
        pane_size.map(f64::from),
        state.shape_xyz,
        state.spacing_xyz,
        state.focus,
        state.zoom,
    ) else {
        return;
    };
    for tile in tiles {
        tile.screen_frame = viewport.project_frame(tile.world_frame);
    }
}

pub(in crate::app) async fn build_raw_plane_tiles(
    state: RawPlaneState,
    plane: Plane,
    cut: u32,
    canvas: &web_sys::HtmlCanvasElement,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    cancellation: &CancellationToken,
) -> Result<(u32, u32, Vec<RawPlaneTile>, Vec<RawChunkRequest>, bool), String> {
    cancellation.check()?;
    if let Some(owner) = state.owner_token.as_ref() {
        owner.check()?;
    }
    let dataset = state.dataset.clone();
    let shape0 = state.shape_xyz;
    let pyramid = state.pyramid_shapes_xyz.clone();
    if pyramid.is_empty() {
        return Err("image pyramid metadata is not loaded".into());
    }
    let (width, height) = physical_size(&canvas.clone().into());
    if width == 0 || height == 0 {
        return Err("image pane has no drawable extent".into());
    }
    let layers = state.layers.clone();
    let visible = layers
        .iter()
        .filter(|layer| layer.visible)
        .collect::<Vec<_>>();
    if visible.is_empty() {
        return Ok((width, height, Vec::new(), Vec::new(), true));
    }
    let zoom = state.zoom;
    let level = plane_tile_level(
        plane,
        shape0,
        &pyramid,
        [width, height],
        zoom,
        state.spacing_xyz,
    );
    let levels = visible
        .iter()
        .map(|layer| {
            level.min(
                layer
                    .storage
                    .as_ref()
                    .map_or(level, |value| value.levels.saturating_sub(1) as usize),
            ) as u32
        })
        .collect::<Vec<_>>();
    let authorities = api::layer_source_authorities(&layers, state.timepoint)?;
    let plan_key = SourcePlanKey::new(
        &state.origin,
        &dataset,
        &state.source_revision,
        state.timepoint,
        levels.clone(),
        &layers,
    );
    // End the RefCell borrow before a cache miss awaits the network. The three plane effects
    // start together; retaining the match scrutinee's temporary borrow across this `await` makes
    // the other panes panic even though JavaScript executes them on one thread.
    let plan = loop {
        if let Some(plan) = state.source_plan_cache.get(&plan_key) {
            break plan;
        }
        if let Some(claim) = state.source_plan_cache.claim(plan_key.clone()) {
            let recipe = TileDisplayRecipe::from_layers(&layers, &state.windows);
            let target = api::route_target::<newvolim_api_contracts::endpoints::PortableSourcePlan>(
                &state.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &newvolim_protocol::NoParameters {},
            )?;
            let body =
                newvolim_protocol::ScenePlanRequest::new(newvolim_protocol::ScenePlanParameters {
                    authorities: authorities.clone(),
                    recipe: Some(recipe),
                    width,
                    height,
                    timepoint: Some(state.timepoint),
                    orbit_x: 0,
                    orbit_y: 0,
                    zoom: 1.0,
                    orientation: None,
                    focus_xyz: None,
                    levels: Some(levels.clone()),
                    excluded_channels: None,
                    isosurfaces: None,
                })?;
            let fetched: newvolim_residency::SourcePlan = post_route(&target, &body)
                .await
                .map_err(|error| error.to_string())?;
            let returned = fetched
                .layers
                .iter()
                .map(|layer| newvolim_protocol::LayerSourceAuthority {
                    layer_id: layer.layer_id,
                    source: layer.source.clone(),
                })
                .collect::<Vec<_>>();
            if returned != authorities {
                return Err("source plan authority differs from the requested layer set".into());
            }
            cancellation.check()?;
            let fetched = Arc::new(fetched);
            claim.complete(fetched.clone());
            break fetched;
        }
        if !state.source_plan_cache.wait(plan_key.clone()).await {
            cancellation.check()?;
        }
    };
    let (h_axis, v_axis, cut_axis) = plane.axes();
    let focus = state.focus;
    let viewport = PlaneViewport::new(
        plane,
        cut,
        [f64::from(width), f64::from(height)],
        shape0,
        state.spacing_xyz,
        focus,
        zoom,
    )
    .ok_or("invalid plane viewport")?;
    let world_bounds = viewport.visible_bounds();
    let cache = state.cache.clone();
    let reference_transform = layers
        .iter()
        .find(|layer| layer.instance_id == "primary" || layer.layer_id == 0)
        .or_else(|| layers.first())
        .map(|layer| layer.transform)
        .ok_or("source plan has no reference image")?;
    let mut mappings = HashMap::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        let mapping = PlaneLayerMapping::new(reference_transform, layer.voxel_to_world)
            .ok_or_else(|| format!("image {} has a singular calibration", display_layer.name))?;
        let (source_bounds, source_cut) = mapping
            .source_plane_bounds(plane, world_bounds, f64::from(cut) + 0.5)
            .map_err(|message| format!("image {}: {message}", display_layer.name))?;
        mappings.insert(layer.layer_id, (mapping, source_bounds, source_cut));
    }
    let mut desired = Vec::<RawChunkRequest>::new();
    let mut needed = Vec::<RawChunkRequest>::new();
    for layer in &plan.layers {
        let Some((mapping, mapped_bounds, mapped_cut)) = mappings.get(&layer.layer_id).copied()
        else {
            continue;
        };
        let dims = layer.dimensions_xyz;
        let chunks = layer.chunk_shape_xyz;
        if mapped_cut < 0.0 || mapped_cut >= f64::from(dims[cut_axis]) {
            continue;
        }
        let source_cut = mapped_cut.floor() as u32;
        let source_bounds = [
            mapped_bounds[0].floor().clamp(0.0, f64::from(dims[h_axis])) as u32,
            mapped_bounds[1].floor().clamp(0.0, f64::from(dims[v_axis])) as u32,
            mapped_bounds[2].ceil().clamp(0.0, f64::from(dims[h_axis])) as u32,
            mapped_bounds[3].ceil().clamp(0.0, f64::from(dims[v_axis])) as u32,
        ];
        if source_bounds[2] <= source_bounds[0] || source_bounds[3] <= source_bounds[1] {
            continue;
        }
        let mut minimum = [0_u32; 3];
        let mut maximum = [0_u32; 3];
        minimum[h_axis] = source_bounds[0] / chunks[h_axis];
        minimum[v_axis] = source_bounds[1] / chunks[v_axis];
        minimum[cut_axis] = source_cut / chunks[cut_axis];
        maximum[h_axis] = source_bounds[2].saturating_sub(1) / chunks[h_axis];
        maximum[v_axis] = source_bounds[3].saturating_sub(1) / chunks[v_axis];
        maximum[cut_axis] = minimum[cut_axis];
        let counts = std::array::from_fn::<_, 3, _>(|axis| dims[axis].div_ceil(chunks[axis]));
        for z in minimum[2]..=maximum[2] {
            for y in minimum[1]..=maximum[1] {
                for x in minimum[0]..=maximum[0] {
                    let xyz = [x, y, z];
                    let chunk_index = x + counts[0] * (y + counts[1] * z);
                    for channel in &layer.channels {
                        if !raw_plane_channel_enabled(&layers, layer.layer_id, channel.source_index)
                        {
                            continue;
                        }
                        let request = RawChunkRequest {
                            source: newvolim_residency::ChunkRequest {
                                layer_id: layer.layer_id,
                                source: layer.source.clone(),
                                level: layer.level,
                                source_index: channel.source_index,
                                scalar_encoding: layer.scalar_encoding,
                                ordinal: channel.ordinal,
                                chunk_index,
                                chunk_xyz: newvolim_protocol::Xyz::from(xyz),
                            },
                            plane,
                            source_cut,
                            priority: {
                                let center_h = f64::from(xyz[h_axis] * chunks[h_axis])
                                    + f64::from(chunks[h_axis].min(
                                        dims[h_axis].saturating_sub(xyz[h_axis] * chunks[h_axis]),
                                    )) * 0.5;
                                let center_v = f64::from(xyz[v_axis] * chunks[v_axis])
                                    + f64::from(chunks[v_axis].min(
                                        dims[v_axis].saturating_sub(xyz[v_axis] * chunks[v_axis]),
                                    )) * 0.5;
                                let source_focus = mapping.reference_to_source(focus);
                                let focus_h = source_focus[h_axis];
                                let focus_v = source_focus[v_axis];
                                ((center_h - focus_h) / f64::from(chunks[h_axis].max(1))).powi(2)
                                    + ((center_v - focus_v) / f64::from(chunks[v_axis].max(1)))
                                        .powi(2)
                            },
                        };
                        desired.push(request.clone());
                        if !cache.contains(&request) {
                            needed.push(request);
                        }
                    }
                }
            }
        }
    }
    needed.sort_by(|left, right| left.priority.total_cmp(&right.priority));
    let intensity_complete = needed.is_empty();
    if fetch_missing {
        let count = ProgressivePlaneFetchPolicy::SHARED.count(needed.len(), fetch_limit);
        fetch_source_chunk_requests(
            &state.origin,
            &dataset,
            &cache,
            &needed[..count],
            state.batch_generation,
            state.render_client,
            state.render_stream,
            cancellation,
        )
        .await?;
    }
    let windows = &state.windows;
    let mut output = Vec::new();
    for layer in &plan.layers {
        let Some(display_layer) = layers.iter().find(|value| value.layer_id == layer.layer_id)
        else {
            continue;
        };
        let dims = layer.dimensions_xyz;
        let chunks = layer.chunk_shape_xyz;
        let Some((mapping, _, mapped_cut)) = mappings.get(&layer.layer_id).copied() else {
            continue;
        };
        if mapped_cut < 0.0 || mapped_cut >= f64::from(dims[cut_axis]) {
            continue;
        }
        let source_cut = mapped_cut.floor() as u32;
        for channel in &layer.channels {
            let Some(display) = display_layer
                .channels
                .iter()
                .find(|value| value.source_index as u32 == channel.source_index && value.enabled)
            else {
                continue;
            };
            for request in desired.iter().filter(|request| {
                request.source.layer_id == layer.layer_id
                    && request.source.source_index == channel.source_index
                    && request.source.level == layer.level
            }) {
                let xyz = request.source.chunk_xyz;
                let origin = std::array::from_fn::<_, 3, _>(|axis| xyz.0[axis] * chunks[axis]);
                let extent = std::array::from_fn::<_, 3, _>(|axis| {
                    chunks[axis].min(dims[axis].saturating_sub(origin[axis]))
                });
                let source_point = |u: f64, v: f64| {
                    let mut point = [0.0; 3];
                    point[h_axis] = u;
                    point[v_axis] = v;
                    point[cut_axis] = f64::from(source_cut) + 0.5;
                    mapping.source_to_reference(point)
                };
                let p0 = source_point(f64::from(origin[h_axis]), f64::from(origin[v_axis]));
                let pu = source_point(
                    f64::from(origin[h_axis] + extent[h_axis]),
                    f64::from(origin[v_axis]),
                );
                let pv = source_point(
                    f64::from(origin[h_axis]),
                    f64::from(origin[v_axis] + extent[v_axis]),
                );
                let world_frame = [
                    p0[h_axis],
                    p0[v_axis],
                    pu[h_axis] - p0[h_axis],
                    pu[v_axis] - p0[v_axis],
                    pv[h_axis] - p0[h_axis],
                    pv[v_axis] - p0[v_axis],
                ];
                let screen_frame = viewport.project_frame(world_frame).map(f64::from);
                let screen_points = [
                    [screen_frame[0], screen_frame[1]],
                    [
                        screen_frame[0] + screen_frame[2],
                        screen_frame[1] + screen_frame[3],
                    ],
                    [
                        screen_frame[0] + screen_frame[4],
                        screen_frame[1] + screen_frame[5],
                    ],
                    [
                        screen_frame[0] + screen_frame[2] + screen_frame[4],
                        screen_frame[1] + screen_frame[3] + screen_frame[5],
                    ],
                ];
                let outside = screen_points.iter().all(|point| point[0] <= 0.0)
                    || screen_points.iter().all(|point| point[1] <= 0.0)
                    || screen_points
                        .iter()
                        .all(|point| point[0] >= f64::from(width))
                    || screen_points
                        .iter()
                        .all(|point| point[1] >= f64::from(height));
                if outside {
                    continue;
                }
                let Some(source_values) = cache.get(&request) else {
                    continue;
                };
                let chunk_index = request.source.chunk_index;
                let local_cut = source_cut - origin[cut_axis];
                let expected = extent[h_axis] as usize * extent[v_axis] as usize;
                if source_values.len() != expected {
                    return Err(format!(
                        "decoded plane chunk {chunk_index} has {} values, expected {expected}",
                        source_values.len()
                    ));
                }
                let values = RawTextureValues::Source(source_values);
                let window = windows
                    .get(&(layer.layer_id, display.source_index))
                    .copied()
                    .unwrap_or([display.window_start, display.window_end]);
                output.push(RawPlaneTile {
                    key: RawTextureKey::Source {
                        chunk: cache.key(&request),
                        local_cut,
                    },
                    values,
                    width: extent[h_axis],
                    height: extent[v_axis],
                    world_frame,
                    screen_frame: screen_frame.map(|value| value as f32),
                    window: [window[0] as f32, window[1] as f32],
                    color: display.color_srgb.map(|value| f32::from(value) / 255.0),
                    opacity: display.opacity,
                    inverted: display.inverted,
                    uv_rect: [0.0, 0.0, 1.0, 1.0],
                    outline: false,
                });
            }
        }
    }
    let (label_tiles, labels_complete) = build_raw_label_tiles(
        &state,
        plane,
        cut,
        viewport,
        fetch_missing,
        fetch_limit,
        canvas,
        cancellation,
    )
    .await?;
    output.extend(label_tiles);
    Ok((
        width,
        height,
        output,
        desired,
        (intensity_complete || needed.iter().all(|request| cache.contains(request)))
            && labels_complete,
    ))
}

async fn build_raw_label_tiles(
    state: &RawPlaneState,
    plane: Plane,
    cut: u32,
    viewport: PlaneViewport,
    fetch_missing: bool,
    fetch_limit: Option<usize>,
    canvas: &web_sys::HtmlCanvasElement,
    cancellation: &CancellationToken,
) -> Result<(Vec<RawPlaneTile>, bool), String> {
    cancellation.check()?;
    const EDGE: u32 = 512;
    let pane_size = viewport.pane_size.map(|n| n as u32);
    let focus = viewport.focus_xyz;
    let world_bounds = viewport.visible_bounds();
    let (h_axis, v_axis, _) = plane.axes();
    #[derive(Clone)]
    struct PlannedLabelTile {
        layer: usize,
        level_shape: [u32; 3],
        tile_u: u32,
        tile_v: u32,
        target: api::RouteTarget<newvolim_api_contracts::endpoints::LabelsRawPlaneTile>,
        key: RawLabelTileKey,
        priority: f64,
    }

    let mut planned = Vec::new();
    for (layer_index, layer) in state.labels.iter().enumerate() {
        cancellation.check()?;
        if !label_supports_plane(layer.summary.shape_xyz, plane) || layer.summary.levels.is_empty()
        {
            continue;
        }
        let level = plane_tile_level(
            plane,
            layer.summary.shape_xyz,
            &layer.summary.levels,
            pane_size,
            state.zoom,
            state.spacing_xyz,
        );
        let level_shape = layer.summary.levels[level];
        let source_bounds = [
            (world_bounds[0] * f64::from(level_shape[h_axis])
                / f64::from(state.shape_xyz[h_axis].max(1)))
            .floor()
            .max(0.0) as u32,
            (world_bounds[1] * f64::from(level_shape[v_axis])
                / f64::from(state.shape_xyz[v_axis].max(1)))
            .floor()
            .max(0.0) as u32,
            (world_bounds[2] * f64::from(level_shape[h_axis])
                / f64::from(state.shape_xyz[h_axis].max(1)))
            .ceil()
            .min(f64::from(level_shape[h_axis])) as u32,
            (world_bounds[3] * f64::from(level_shape[v_axis])
                / f64::from(state.shape_xyz[v_axis].max(1)))
            .ceil()
            .min(f64::from(level_shape[v_axis])) as u32,
        ];
        if source_bounds[2] <= source_bounds[0] || source_bounds[3] <= source_bounds[1] {
            continue;
        }
        let minimum = [source_bounds[0] / EDGE, source_bounds[1] / EDGE];
        let maximum = [
            source_bounds[2].saturating_sub(1) / EDGE,
            source_bounds[3].saturating_sub(1) / EDGE,
        ];
        for tile_v in minimum[1]..=maximum[1] {
            for tile_u in minimum[0]..=maximum[0] {
                let key = RawLabelTileKey {
                    origin: state.origin.clone(),
                    dataset: state.dataset.clone(),
                    label: layer.summary.name.clone(),
                    plane: plane.index() as u8,
                    level: level as u32,
                    cut,
                    tile_u,
                    tile_v,
                    timepoint: state.timepoint,
                    source_revision: state.source_revision.clone(),
                    publication: state.publication,
                    content_revision: layer.summary.content_revision.clone(),
                    label_revision: state.label_content_revision,
                };
                let target =
                    api::route_target::<newvolim_api_contracts::endpoints::LabelsRawPlaneTile>(
                        &state.origin,
                        &newvolim_api_contracts::endpoints::DatasetLabelTilePath {
                            dataset: state.dataset.clone(),
                            label: layer.summary.name.clone(),
                            plane: plane.route_token().into(),
                            level,
                            cut,
                            tile_u,
                            tile_v,
                        },
                        &newvolim_protocol::LabelTileQuery {
                            content_authority: Some(newvolim_protocol::QueryValueV1(
                                newvolim_protocol::LabelContentAuthority {
                                    dataset_id: state.canonical_dataset_id.clone(),
                                    publication: state.publication,
                                    source_revision: state.source_revision.clone(),
                                    label: layer.summary.name.clone(),
                                    content_revision: layer.summary.content_revision.clone(),
                                },
                            )),
                            v: 0,
                            t: state.timepoint,
                            source_revision: Some(state.source_revision.clone()),
                            label_revision: Some(state.label_content_revision),
                            outline: false,
                            selected: None,
                            selected_entity: None,
                            opacity: 1.0,
                            z: 0,
                            table: None,
                            column: None,
                            min: None,
                            max: None,
                            objects: None,
                            toggled_only: false,
                            review_revision: None,
                            segment_map_revision: None,
                            color_domain: None,
                            identity_generation: None,
                            fragments: false,
                            gate: None,
                            highlight_gate: None,
                        },
                    )?;
                let center_u = (f64::from(tile_u) + 0.5) * f64::from(EDGE);
                let center_v = (f64::from(tile_v) + 0.5) * f64::from(EDGE);
                let focus_u = focus[h_axis] * f64::from(level_shape[h_axis])
                    / f64::from(state.shape_xyz[h_axis].max(1));
                let focus_v = focus[v_axis] * f64::from(level_shape[v_axis])
                    / f64::from(state.shape_xyz[v_axis].max(1));
                planned.push(PlannedLabelTile {
                    layer: layer_index,
                    level_shape,
                    tile_u,
                    tile_v,
                    target,
                    key,
                    priority: ((center_u - focus_u) / f64::from(EDGE)).powi(2)
                        + ((center_v - focus_v) / f64::from(EDGE)).powi(2),
                });
            }
        }
    }

    let mut missing = planned
        .iter()
        .filter(|tile| state.label_cache.get(&tile.key).is_none())
        .cloned()
        .collect::<Vec<_>>();
    missing.sort_by(|left, right| left.priority.total_cmp(&right.priority));
    if fetch_missing {
        let count = ProgressivePlaneFetchPolicy::SHARED.count(missing.len(), fetch_limit);
        let fetches = missing.into_iter().take(count).map(|tile| {
            let cache = state.label_cache.clone();
            let cancellation = cancellation.clone();
            async move {
                if cache.get(&tile.key).is_some() {
                    return Ok(());
                }
                let claim = cache.claim_fetch(&tile.key);
                if let Some(claim) = claim {
                    let bytes = get_route_bytes(&tile.target)
                        .await
                        .map_err(|error| error.to_string())?;
                    cancellation.check()?;
                    let decoded = newvolim_protocol::BinaryLabelTile::decode(&bytes)?;
                    claim.complete(Arc::new(decoded));
                } else {
                    if !cache.wait_for_fetch(&tile.key).await {
                        return Err(format!(
                            "shared label tile fetch ended without inserting {}",
                            tile.target
                        ));
                    }
                    cancellation.check()?;
                    if cache.get(&tile.key).is_none() {
                        return Err(format!(
                            "shared label tile notification omitted {}",
                            tile.target
                        ));
                    }
                }
                Ok::<(), String>(())
            }
        });
        let outcomes = futures::stream::iter(fetches)
            .buffer_unordered(ProgressivePlaneFetchPolicy::SHARED.concurrency)
            .collect::<Vec<_>>()
            .await;
        if let Some(error) = outcomes.into_iter().find_map(Result::err) {
            return Err(error.to_string());
        }
    }

    let mut output = Vec::new();
    let mut complete = true;
    for planned in planned {
        cancellation.check()?;
        let Some(tile) = state.label_cache.get(&planned.key) else {
            complete = false;
            continue;
        };
        let layer = &state.labels[planned.layer];
        let texture_key = RawTextureKey::Label {
            tile: planned.key.clone(),
            presentation_revision: state.label_presentation_revision,
        };
        let words = if plane_webgl_has_texture(canvas, &texture_key.webgl_key()) {
            None
        } else {
            let mut words = Vec::with_capacity(tile.ids.len() * 4);
            for id in &tile.ids {
                let visible_id = if layer.isolate && !layer.selected.contains(id) {
                    0
                } else {
                    *id
                };
                words.push(visible_id as u32);
                words.push((visible_id >> 32) as u32);
                words.push(
                    u32::from(layer.selected.contains(id))
                        | (u32::from(layer.hovered.contains(id)) << 1),
                );
                words.push(0);
            }
            Some(words.into())
        };
        let source_x = planned.tile_u * EDGE;
        let source_y = planned.tile_v * EDGE;
        let base_h0 = f64::from(source_x) * f64::from(state.shape_xyz[h_axis])
            / f64::from(planned.level_shape[h_axis].max(1));
        let base_h1 = f64::from(source_x + tile.interior_width)
            * f64::from(state.shape_xyz[h_axis])
            / f64::from(planned.level_shape[h_axis].max(1));
        let base_v0 = f64::from(source_y) * f64::from(state.shape_xyz[v_axis])
            / f64::from(planned.level_shape[v_axis].max(1));
        let base_v1 = f64::from(source_y + tile.interior_height)
            * f64::from(state.shape_xyz[v_axis])
            / f64::from(planned.level_shape[v_axis].max(1));
        let lo = viewport.voxel_to_screen([base_h0, base_v0]);
        let hi = viewport.voxel_to_screen([base_h1, base_v1]);
        let rect = [lo[0], lo[1], hi[0], hi[1]];
        let tw = tile.texture_width as f32;
        let th = tile.texture_height as f32;
        output.push(RawPlaneTile {
            key: texture_key,
            values: RawTextureValues::Label(words),
            width: tile.texture_width,
            height: tile.texture_height,
            world_frame: [
                base_h0,
                base_v0,
                base_h1 - base_h0,
                0.0,
                0.0,
                base_v1 - base_v0,
            ],
            screen_frame: [
                rect[0] as f32,
                rect[1] as f32,
                (rect[2] - rect[0]) as f32,
                0.0,
                0.0,
                (rect[3] - rect[1]) as f32,
            ],
            window: [0.0, 1.0],
            color: [1.0; 3],
            opacity: layer.opacity,
            inverted: false,
            uv_rect: [
                tile.interior_x as f32 / tw,
                tile.interior_y as f32 / th,
                (tile.interior_x + tile.interior_width) as f32 / tw,
                (tile.interior_y + tile.interior_height) as f32 / th,
            ],
            outline: layer.outline,
        });
    }
    Ok((output, complete))
}

async fn fetch_source_chunk_requests(
    origin: &str,
    dataset: &str,
    cache: &RawChunkCache,
    missing: &[RawChunkRequest],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
    cancellation: &CancellationToken,
) -> Result<(), String> {
    cancellation.check()?;
    let mut owners = Vec::new();
    let owner_claims = Rc::new(RefCell::new(HashMap::new()));
    let mut waiters = Vec::new();
    for request in missing {
        if cache.get(request).is_some() {
            continue;
        }
        if let Some(claim) = cache.claim_fetch(request) {
            owners.push(request.clone());
            owner_claims.borrow_mut().insert(cache.key(request), claim);
        } else {
            waiters.push(request.clone());
        }
    }
    let mut groups =
        HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity, Plane, u32), Vec<_>>::new();
    for request in &owners {
        groups
            .entry((
                request.source.layer_id,
                request.source.level,
                request.source.source_index,
                request.source.source.clone(),
                request.plane,
                request.source_cut,
            ))
            .or_default()
            .push(request.clone());
    }
    let target = api::route_target::<newvolim_api_contracts::endpoints::PortableSourceChunks>(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        },
        &newvolim_protocol::NoParameters {},
    )?;
    let fetches = groups.into_iter().map(
        |((layer_id, level, source_index, source, plane, cut), requests)| {
            let target = target.clone();
            let owner_claims = owner_claims.clone();
            let cancellation = cancellation.clone();
            async move {
                for batch in requests.chunks(CHUNKS_PER_REQUEST) {
                    cancellation.check()?;
                    let body = SourcePlaneChunksRequest {
                        render_client,
                        batch_generation,
                        render_stream,
                        source: source.clone(),
                        layer_id,
                        level,
                        source_index,
                        plane,
                        cut,
                        chunks: batch
                            .iter()
                            .map(|request| request.source.chunk_xyz)
                            .collect(),
                    };
                    let mut retry = PlaneRetryState::default();
                    let bytes = loop {
                        match post_route_bytes(&target, &body).await {
                            Ok(bytes) => break bytes,
                            Err(error) => match retry.retry_delay(error.status_code()) {
                                Some(delay) => {
                                    gloo_timers::future::TimeoutFuture::new(delay).await;
                                    cancellation.check()?;
                                }
                                None => return Err(error.to_string()),
                            },
                        }
                    };
                    cancellation.check()?;
                    let chunks = source_chunks_from_le_bytes(&bytes, batch.len())?;
                    for (request, values) in batch.iter().zip(chunks) {
                        cancellation.check()?;
                        let key = cache.key(request);
                        let claim = owner_claims
                            .borrow_mut()
                            .remove(&key)
                            .ok_or("source chunk fetch lost its ownership claim")?;
                        claim.complete(Arc::new(values));
                    }
                }
                Ok::<(), String>(())
            }
        },
    );
    let outcomes = futures::stream::iter(fetches)
        .buffer_unordered(ProgressivePlaneFetchPolicy::SHARED.concurrency)
        .collect::<Vec<_>>()
        .await;
    if let Some(error) = outcomes.into_iter().find_map(Result::err) {
        return Err(error.to_string());
    }
    drop(owner_claims);
    for request in waiters {
        cancellation.check()?;
        if !cache.wait_for_fetch(&request).await || cache.get(&request).is_none() {
            return Err(format!(
                "shared source chunk fetch ended without inserting chunk {}",
                request.source.chunk_index
            ));
        }
    }
    Ok(())
}

pub(in crate::app) async fn fetch_chunk_requests(
    origin: &str,
    dataset: &str,
    cache: &newvolim_residency::ChunkCache,
    missing: &[newvolim_residency::ChunkRequest],
    batch_generation: u64,
    render_client: newvolim_protocol::RenderClientId,
    render_stream: newvolim_protocol::RenderStreamId,
) -> Result<(), String> {
    let mut owners = Vec::new();
    let mut waiters = Vec::new();
    for request in missing {
        if cache.get(request).is_some() {
            continue;
        }
        if let Some(claim) = cache.claim_fetch(request) {
            owners.push((request.clone(), claim));
        } else {
            waiters.push(request.clone());
        }
    }
    let mut groups = HashMap::<(u64, u32, u32, newvolim_protocol::SourceIdentity), Vec<_>>::new();
    for (request, claim) in owners {
        groups
            .entry((
                request.layer_id,
                request.level,
                request.source_index,
                request.source.clone(),
            ))
            .or_default()
            .push((request, claim));
    }
    let target = api::route_target::<newvolim_api_contracts::endpoints::PortableChunks>(
        origin,
        &newvolim_api_contracts::endpoints::DatasetPath {
            dataset: dataset.to_owned(),
        },
        &newvolim_protocol::NoParameters {},
    )?;
    let fetches = groups
        .into_iter()
        .map(|((layer_id, level, source_index, source), requests)| {
            let target = target.clone();
            async move {
                let mut pending = requests;
                while !pending.is_empty() {
                    let rest = if pending.len() > CHUNKS_PER_REQUEST {
                        pending.split_off(CHUNKS_PER_REQUEST)
                    } else {
                        Vec::new()
                    };
                    let batch = std::mem::replace(&mut pending, rest);
                    let body = SceneChunksRequest {
                        render_client,
                        batch_generation,
                        render_stream,
                        source: source.clone(),
                        layer_id,
                        level,
                        source_index,
                        chunks: batch.iter().map(|(request, _)| request.chunk_xyz).collect(),
                    };
                    let mut retry = PlaneRetryState::default();
                    let bytes = loop {
                        match post_route_bytes(&target, &body).await {
                            Ok(bytes) => break bytes,
                            Err(error) => match retry.retry_delay(error.status_code()) {
                                Some(delay) => {
                                    gloo_timers::future::TimeoutFuture::new(delay).await;
                                }
                                None => return Err(error.to_string()),
                            },
                        }
                    };
                    let chunks = chunks_from_le_bytes(&bytes, batch.len())?;
                    for ((_, claim), words) in batch.into_iter().zip(chunks) {
                        claim.complete(words);
                    }
                }
                Ok::<(), String>(())
            }
        });
    // Distinct channels and image layers have no cache dependency. Fetch a few together so a
    // three-colour image takes one network/decode round rather than three, without letting an
    // unusually large composite fan out unbounded work on the server.
    let outcomes = futures::stream::iter(fetches)
        .buffer_unordered(ProgressivePlaneFetchPolicy::SHARED.concurrency)
        .collect::<Vec<_>>()
        .await;
    if let Some(error) = outcomes.into_iter().find_map(Result::err) {
        return Err(error.to_string());
    }
    for request in waiters {
        if !cache.wait_fetch(&request).await || cache.get(&request).is_none() {
            return Err(format!(
                "shared chunk fetch ended without inserting chunk {}",
                request.chunk_index
            ));
        }
    }
    Ok(())
}
