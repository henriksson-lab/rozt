//! Unified selection: one model for everything the user can point at in the 2D panes and the
//! 3D view.
//!
//! - **Image layers** are held by [`PoseTool`] (the selected layers are what the move/rotate
//!   gizmo transforms; the fixed reference image can be selected but is never moved).
//! - **Annotations** (points, regions, landmarks, boxes, vessel graphs) are held by the annotation
//!   store's selected object; for a graph the nearest **edge** is selected too.
//!
//! Click in a pane (Pan tool, the default) selects what is under the pointer: an annotation
//! drawn within a few pixels, else the image layer whose displayed tissue is at the point (the
//! server's tissue probe, so the large empty canvases of whole-organ images do not count; the
//! layer drawn on top wins). Shift or Ctrl/Cmd adds or removes; a click on nothing clears the
//! selection; Esc clears it too. Hovering shows the name of what is under the pointer.
//!
//! Hit-testing is done per click (and once per hover pause), never per frame: annotation
//! geometry is tested on the CPU against the shown slice only, image layers by one pick request.
use crate::app::application::session::Session;
use crate::app::core::request_authority::RequestAuthority;
use crate::app::features::annotations::instance_annotations::landmark_plane_geometry;
use crate::app::features::layer_pose::PoseTool;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::http_client::post_route_abortable;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_api_contracts::endpoints::{self, SceneObjectHit, SceneObjectPickRequest, SceneObjectTarget};
use newvolim_protocol::{AnnotationSemantic, NoParameters, OrthogonalPlane as Plane};
use newvolim_scene::authoring::{Annotation, AnnotationContentKind};

/// Pointer rest before the hover name is looked up.
const HOVER_DELAY_MS: u32 = 300;
/// Pick radius for annotations, in screen pixels.
const ANNOTATION_PICK_PX: f64 = 8.0;
/// Pick radius for fitting links, in screen pixels.
const LINK_PICK_PX: f64 = 6.0;

/// What was hit by a 2D or 3D pick.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) enum Picked {
    /// An image layer (instance id) and its display name.
    Layer { instance: String, name: String },
    /// An annotation of the active annotation image.
    Annotation { layer: u64, id: u64, edge: Option<String>, name: String },
    /// An annotation of another image (the annotation editor switches to that image).
    PeerAnnotation { instance: String, layer: u64, id: u64, edge: Option<String>, graph: bool, name: String },
}

impl Picked {
    pub(in crate::app) fn name(&self) -> &str {
        match self {
            Self::Layer { name, .. } | Self::Annotation { name, .. } | Self::PeerAnnotation { name, .. } => name,
        }
    }
}

/// Lightweight name tooltip near the pointer.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct HoverTip {
    pub client: [i32; 2],
    pub text: String,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct Selection {
    session: Session,
    pose: PoseTool,
    /// Captured at provide time: window listeners run outside the component tree's context.
    editor: Option<crate::app::features::deformation::DeformationEditor>,
    /// Selected edge of the selected graph annotation: (annotation id, edge id).
    edge: RwSignal<Option<(u64, String)>>,
    tip: RwSignal<Option<HoverTip>>,
    hover_generation: StoredValue<u64>,
    hover_requests: RequestAuthority<u64>,
    click_generation: StoredValue<u64>,
    click_requests: RequestAuthority<u64>,
}

impl Selection {
    pub(in crate::app) fn provide(session: Session, pose: PoseTool) -> Self {
        let editor = use_context::<crate::app::features::deformation::DeformationEditor>();
        let selection = Self {
            session,
            pose,
            editor,
            edge: RwSignal::new(None),
            tip: RwSignal::new(None),
            hover_generation: StoredValue::new(0),
            hover_requests: RequestAuthority::new(),
            click_generation: StoredValue::new(0),
            click_requests: RequestAuthority::new(),
        };
        // The edge belongs to its annotation.
        Effect::new(move |_| {
            let selected = session.resources.annotations().selected.get();
            if selection.edge.with_untracked(|edge| edge.as_ref().is_some_and(|(id, _)| Some(*id) != selected)) {
                selection.edge.set(None);
            }
        });
        // The Deform tools act on the first selected image layer.
        if let Some(editor) = editor {
            Effect::new(move |_| {
                if let Some(first) = pose.selection().with(|selected| selected.first().cloned()) {
                    if untrack(|| editor.target()).as_deref() != Some(first.as_str()) {
                        editor.set_target(Some(first));
                    }
                }
            });
        }
        provide_context(selection);
        selection
    }

    pub(in crate::app) fn pose(self) -> PoseTool {
        self.pose
    }

    /// Selected graph edge id of the selected annotation (tracked).
    pub(in crate::app) fn edge(self) -> Option<String> {
        let selected = self.session.resources.annotations().selected.get()?;
        self.edge.with(|edge| edge.as_ref().filter(|(id, _)| *id == selected).map(|(_, edge)| edge.clone()))
    }

    pub(in crate::app) fn set_edge(self, edge: Option<String>) {
        let selected = self.session.resources.annotations().selected.get_untracked();
        self.edge.set(selected.zip(edge));
    }

    pub(in crate::app) fn tip(self) -> ReadSignal<Option<HoverTip>> {
        self.tip.read_only()
    }

    /// Number of selected objects (tracked).
    pub(in crate::app) fn count(self) -> usize {
        self.pose.selection().with(Vec::len)
            + usize::from(self.session.resources.annotations().selected.get().is_some())
            + usize::from(
                crate::app::features::fitting::FittingState::get().is_some_and(|fitting| fitting.selected().with(Option::is_some)),
            )
    }

    /// Whether anything is selected (untracked).
    pub(in crate::app) fn is_empty_untracked(self) -> bool {
        untrack(|| self.count() == 0)
    }

    /// Select nothing.
    pub(in crate::app) fn clear(self) {
        if let Some(fitting) = crate::app::features::fitting::FittingState::get() {
            fitting.select(None);
        }
        self.pose.select_only(self.session, None);
        if self.session.resources.annotations().selected.get_untracked().is_some() {
            self.session.resources.annotations().dispatch(AnnotationCommand::SelectObject(None));
        }
        self.edge.set(None);
    }

    /// Select (replace) or add/remove (`toggle`) what a pick found.
    pub(in crate::app) fn apply(self, picked: Picked, toggle: bool) {
        let session = self.session;
        match picked {
            Picked::Layer { instance, .. } => {
                if toggle {
                    self.pose.toggle(session, instance);
                } else {
                    self.select_annotation_none();
                    self.pose.select_only(session, Some(instance));
                }
            }
            Picked::Annotation { layer, id, edge, .. } => {
                if !toggle {
                    self.pose.select_only(session, None);
                }
                let store = session.resources.annotations();
                if toggle && store.selected.get_untracked() == Some(id) && edge.is_none() {
                    self.select_annotation_none();
                    return;
                }
                if store.layer.get_untracked() != Some(layer) {
                    session.annotations.select_layer(Some(layer));
                }
                store.dispatch(AnnotationCommand::SelectObject(Some(id)));
                self.edge.set(edge.map(|edge| (id, edge)));
            }
            Picked::PeerAnnotation { instance, layer, id, edge, graph, .. } => {
                if !toggle {
                    self.pose.select_only(session, None);
                }
                if session.activate_annotation_editor(!graph) && session.switch_annotation_image(instance) {
                    session.annotations.select_layer(Some(layer));
                    session.resources.annotations().dispatch(AnnotationCommand::SelectObject(Some(id)));
                    self.edge.set(edge.map(|edge| (id, edge)));
                }
            }
        }
    }

    fn select_annotation_none(self) {
        if self.session.resources.annotations().selected.get_untracked().is_some() {
            self.session.resources.annotations().dispatch(AnnotationCommand::SelectObject(None));
        }
        self.edge.set(None);
    }

    /// A click in a 2D pane at pane coordinates `at` (reference voxels, in-plane) on the slice
    /// `cut`; `pixel` is one screen pixel in pane units. `toggle`: Shift or Ctrl/Cmd was held.
    pub(in crate::app) fn click_plane(self, plane: Plane, cut: u32, at: [f64; 2], pixel: f64, toggle: bool) {
        self.hover_clear();
        let session = self.session;
        if let Some(fitting) = crate::app::features::fitting::FittingState::get() {
            if fitting.pick_plane(plane, cut, at, pixel * LINK_PICK_PX) {
                if !toggle {
                    self.pose.select_only(session, None);
                    self.select_annotation_none();
                }
                return;
            }
        }
        if let Some(picked) = pick_annotation(session, plane, cut, at, pixel * ANNOTATION_PICK_PX) {
            self.apply(picked, toggle);
            return;
        }
        let voxel = plane_voxel(plane, cut, at);
        let Some(world) = crate::app::features::layer_pose::voxel_to_world(session, voxel) else {
            return;
        };
        let axes = crate::app::features::layer_pose::plane_world_axes(session, plane, voxel);
        self.click_generation.update_value(|g| *g = g.wrapping_add(1));
        let generation = self.click_generation.get_value();
        let requests = self.click_requests;
        spawn_local(async move {
            let hits = pick_plane_layers(session, requests, generation, world, axes).await;
            if self.click_generation.get_value() != generation {
                return;
            }
            match hits {
                Some(hits) => match topmost_layer(session, &hits) {
                    Some(picked) => {
                        if let (false, Picked::Layer { instance, .. }) = (toggle, &picked) {
                            self.select_annotation_none();
                            crate::app::features::layer_pose::select_at(session, self.pose, instance.clone(), plane, Some(world));
                        } else {
                            self.apply(picked, toggle);
                        }
                    }
                    None if !toggle => self.clear(),
                    None => {}
                },
                None => {}
            }
        });
    }

    /// A click in the 3D view at `pixel` of a frame of `extent` pixels.
    pub(in crate::app) fn click_volume(self, pixel: [u32; 2], extent: [u32; 2], toggle: bool) {
        let session = self.session;
        // Links drawn by the renderer are picked first, with the server's projection for this view.
        if let Some(fitting) = crate::app::features::fitting::FittingState::get().filter(|f| f.has_volume_links()) {
            spawn_local(async move {
                if crate::app::features::fitting::volume_links::pick(session, fitting, pixel, extent).await {
                    if !toggle {
                        self.pose.select_only(session, None);
                        self.select_annotation_none();
                    }
                } else {
                    self.click_volume_scene(pixel, extent, toggle);
                }
            });
            return;
        }
        self.click_volume_scene(pixel, extent, toggle);
    }

    /// A 3D click on the scene itself: meshes and image layers.
    fn click_volume_scene(self, pixel: [u32; 2], extent: [u32; 2], toggle: bool) {
        let session = self.session;
        let Some(identity) = session.workspace_requests.identity() else {
            return;
        };
        let Some(shape) = session.resources.workspace().voxel_shape.get_untracked() else {
            return;
        };
        self.click_generation.update_value(|g| *g = g.wrapping_add(1));
        let generation = self.click_generation.get_value();
        let Ok(ticket) = self.click_requests.issue(generation) else {
            return;
        };
        let scene = session.current_scientific_scene();
        let request = SceneObjectPickRequest {
            width: extent[0],
            height: extent[1],
            pixel,
            scene,
            focus_xyz: Some(crate::plane_mapping::normalized_focus_xyz(
                session.render_lifecycle.effective_focus(),
                shape,
            )),
            image_volume_visible: session.resources.presentation().image_volume_visible().get_untracked(),
            plane_world_xyz: None,
            plane_world_axes: None,
            excluded_instances: crate::app::application::session::scene_context_controller::pick_excluded_instances(session),
        };
        let requests = self.click_requests;
        spawn_local(async move {
            let target = crate::transport::core::route_target::<endpoints::SceneObjectsPick>(
                &identity.origin,
                &endpoints::DatasetPath { dataset: identity.route_name.clone() },
                &NoParameters {},
            );
            let result = match target {
                Ok(target) => post_route_abortable(&target, &request, ticket.signal()).await,
                Err(error) => Err(error.into()),
            };
            if !session.workspace_requests.accepts(&identity) || !requests.accepts(&ticket) {
                return;
            }
            requests.finish(&ticket);
            if self.click_generation.get_value() != generation {
                return;
            }
            let Ok(response) = result else {
                return;
            };
            // The nearest hit along the ray: a mesh surface or an image's first tissue.
            let nearest = response
                .hits
                .iter()
                .min_by(|a, b| a.distance.total_cmp(&b.distance))
                .cloned();
            let picked = nearest.and_then(|hit| match hit.target {
                SceneObjectTarget::ImageChannel { layer_id, .. } => layer_pick(session, layer_id),
                SceneObjectTarget::Mesh { id } => {
                    session.surface_controller().selection().set(Some(id));
                    mesh_pick(session, id, &hit.label)
                }
            });
            match picked {
                Some(picked) => self.apply(picked, toggle),
                None if !toggle => self.clear(),
                None => {}
            }
        });
    }

    /// The pointer rests at pane coordinates `at`: show the name of what is under it after a
    /// short pause. Any later call (or [`Self::hover_clear`]) supersedes a pending lookup.
    pub(in crate::app) fn hover_plane(self, plane: Plane, cut: u32, at: [f64; 2], pixel: f64, client: [i32; 2]) {
        self.hover_generation.update_value(|g| *g = g.wrapping_add(1));
        let generation = self.hover_generation.get_value();
        if self.tip.with_untracked(|tip| tip.as_ref().is_some_and(|tip| {
            (tip.client[0] - client[0]).abs() + (tip.client[1] - client[1]).abs() > 6
        })) {
            self.tip.set(None);
        }
        let session = self.session;
        let requests = self.hover_requests;
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(HOVER_DELAY_MS).await;
            if self.hover_generation.get_value() != generation {
                return;
            }
            let text = if let Some(picked) = untrack(|| pick_annotation(session, plane, cut, at, pixel * ANNOTATION_PICK_PX)) {
                Some(picked.name().to_owned())
            } else {
                let voxel = plane_voxel(plane, cut, at);
                let Some(world) = crate::app::features::layer_pose::voxel_to_world(session, voxel) else {
                    return;
                };
                let axes = crate::app::features::layer_pose::plane_world_axes(session, plane, voxel);
                let hits = pick_plane_layers(session, requests, generation, world, axes).await;
                if self.hover_generation.get_value() != generation {
                    return;
                }
                hits.and_then(|hits| layer_names_top_first(session, &hits))
            };
            self.tip.set(text.map(|text| HoverTip { client, text }));
        });
    }

    pub(in crate::app) fn hover_clear(self) {
        self.hover_generation.update_value(|g| *g = g.wrapping_add(1));
        self.hover_requests.retire();
        if self.tip.with_untracked(Option::is_some) {
            self.tip.set(None);
        }
    }

    /// Esc: clear the selection. Returns true when it did something.
    pub(in crate::app) fn handle_escape(self) -> bool {
        let session = self.session;
        if session.scene_context().menu().get_untracked().is_some() {
            return false;
        }
        // An unfinished annotation draft or a knot selection takes Esc first.
        if !session.resources.annotations().draft.with_untracked(Vec::is_empty) {
            return false;
        }
        if let Some(editor) = self.editor {
            if untrack(|| editor.editing()) && crate::app::features::deformation::selection_count(session, editor) > 0 {
                return false;
            }
        }
        self.hover_clear();
        if self.is_empty_untracked() {
            return false;
        }
        self.pose.end_any(session);
        self.clear();
        true
    }
}

fn plane_voxel(plane: Plane, cut: u32, at: [f64; 2]) -> [f64; 3] {
    let (h, v, c) = plane.axes();
    let mut voxel = [0.0; 3];
    voxel[h] = at[0];
    voxel[v] = at[1];
    voxel[c] = f64::from(cut) + 0.5;
    voxel
}

/// Image channels with displayed tissue at `world` on a 2D plane (server tissue probe).
async fn pick_plane_layers(
    session: Session,
    requests: RequestAuthority<u64>,
    generation: u64,
    world: [f64; 3],
    axes: Option<[[f64; 3]; 2]>,
) -> Option<Vec<SceneObjectHit>> {
    let identity = session.workspace_requests.identity()?;
    let ticket = requests.issue(generation).ok()?;
    let request = SceneObjectPickRequest {
        width: 1,
        height: 1,
        pixel: [0, 0],
        scene: session.current_scientific_scene(),
        focus_xyz: None,
        image_volume_visible: false,
        plane_world_xyz: Some(world),
        plane_world_axes: axes,
        excluded_instances: crate::app::application::session::scene_context_controller::pick_excluded_instances(session),
    };
    let target = crate::transport::core::route_target::<endpoints::SceneObjectsPick>(
        &identity.origin,
        &endpoints::DatasetPath { dataset: identity.route_name.clone() },
        &NoParameters {},
    );
    let result = match target {
        Ok(target) => post_route_abortable(&target, &request, ticket.signal()).await,
        Err(error) => Err(error.into()),
    };
    if !session.workspace_requests.accepts(&identity) || !requests.accepts(&ticket) {
        return None;
    }
    requests.finish(&ticket);
    result.ok().map(|response| response.hits)
}

/// Image layers among `hits`, top of the draw order first (later layers are drawn on top).
fn layers_top_first(session: Session, hits: &[SceneObjectHit]) -> Vec<(String, String)> {
    session.resources.workspace().layers.with_untracked(|layers| {
        let mut found = layers
            .iter()
            .enumerate()
            .filter(|(_, layer)| {
                hits.iter().any(|hit| matches!(hit.target, SceneObjectTarget::ImageChannel { layer_id, .. } if layer_id == layer.layer_id))
            })
            .map(|(index, layer)| (index, layer.instance_id.clone(), display_name(layer)))
            .collect::<Vec<_>>();
        found.sort_by_key(|(index, _, _)| std::cmp::Reverse(*index));
        found.into_iter().map(|(_, instance, name)| (instance, name)).collect()
    })
}

fn topmost_layer(session: Session, hits: &[SceneObjectHit]) -> Option<Picked> {
    layers_top_first(session, hits)
        .into_iter()
        .next()
        .map(|(instance, name)| Picked::Layer { instance, name })
}

fn layer_names_top_first(session: Session, hits: &[SceneObjectHit]) -> Option<String> {
    let names = layers_top_first(session, hits);
    let first = names.first()?.1.clone();
    Some(match names.len() {
        1 => first,
        n => format!("{first} (+{} below)", n - 1),
    })
}

pub(in crate::app) fn display_name(layer: &newvolim_protocol::LayerChannelSummary) -> String {
    if layer.name.trim().is_empty() {
        layer.dataset_id.clone()
    } else {
        layer.name.clone()
    }
}

fn layer_pick(session: Session, layer_id: u64) -> Option<Picked> {
    session.resources.workspace().layers.with_untracked(|layers| {
        layers.iter().find(|layer| layer.layer_id == layer_id).map(|layer| Picked::Layer {
            instance: layer.instance_id.clone(),
            name: display_name(layer),
        })
    })
}

/// A 3D mesh hit: the annotation of the active image that carries it, if any.
fn mesh_pick(session: Session, id: u64, label: &str) -> Option<Picked> {
    session.resources.annotations().layers.with_untracked(|layers| {
        layers.iter().find(|layer| layer.annotations.iter().any(|item| item.id == id)).map(|layer| Picked::Annotation {
            layer: layer.id,
            id,
            edge: None,
            name: label.to_owned(),
        })
    })
}

fn annotation_name(item: &Annotation) -> String {
    let name = item.display_name();
    if name.trim().is_empty() {
        format!("Annotation {}", item.id)
    } else {
        name.to_owned()
    }
}

/// The nearest edge of a graph annotation (in display coordinates) to `at` within `radius`.
fn nearest_edge(display: &Annotation, plane: Plane, cut: f64, time: i32, slab: f64, at: [f64; 2], radius: f64) -> Option<String> {
    let Some(AnnotationSemantic::Graph(graph)) = &display.semantic else {
        return None;
    };
    for pad in [radius * 0.25, radius * 0.5, radius] {
        for edge in &graph.edges {
            let mut single = display.clone();
            if let Some(AnnotationSemantic::Graph(g)) = single.semantic.as_mut() {
                g.edges = vec![edge.clone()];
                g.nodes.retain(|node| node.id == edge.source || node.id == edge.target);
            }
            if landmark_plane_geometry(&single, plane, cut, time, slab).is_some_and(|geometry| geometry.contains(at[0], at[1], pad)) {
                return Some(edge.id.clone());
            }
        }
    }
    None
}

/// The annotation drawn within `radius` (pane units) of `at` on the shown slice: the active
/// image's visible annotation layers, then other images' annotations. Smallest area wins.
pub(in crate::app) fn pick_annotation(session: Session, plane: Plane, cut: u32, at: [f64; 2], radius: f64) -> Option<Picked> {
    let store = session.resources.annotations();
    let timepoint = session.resources.workspace().timepoint.get_untracked() as i32;
    let cut_f = f64::from(cut);
    let active_id = store.layer.get_untracked();
    let current_style = session.annotations.current_style();
    let styles = store.styles();
    let mut best: Option<(f64, Picked)> = None;
    fn consider(best: &mut Option<(f64, Picked)>, area: f64, picked: Picked) {
        if best.as_ref().is_none_or(|(best_area, _)| area < *best_area) {
            *best = Some((area, picked));
        }
    }
    for layer in store.layers.get_untracked().into_iter().filter(|layer| layer.visible) {
        // The same visibility rules as the pane overlay that draws these annotations.
        let style = if Some(layer.id) == active_id {
            current_style.clone()
        } else {
            styles.get(&layer.id).cloned().unwrap_or_default()
        };
        let slab = style.slab.max(0.5);
        for item in layer.annotations {
            let box_geometry = if let Some(AnnotationSemantic::Box3d(bounds)) = &item.semantic {
                if item.plane.t != timepoint {
                    continue;
                }
                session.box_slice_geometry(bounds, plane, cut_f)
            } else {
                None
            };
            let display = if box_geometry.is_some() { Some(item.clone()) } else { session.annotation_display_copy(item.clone()) };
            let Some(display) = display else { continue };
            let Some(geometry) = box_geometry.or_else(|| landmark_plane_geometry(&display, plane, cut_f, timepoint, slab)) else {
                continue;
            };
            if !style.filter.as_ref().is_none_or(|name| &display.label == name) {
                continue;
            }
            if display.semantic.is_none()
                && display.orthogonal_plane == plane
                && crate::app::view::raw_plane_annotations::annotation_z_fade(&display, cut as i32, style.slab) <= 0.0
            {
                continue;
            }
            if !geometry.contains(at[0], at[1], radius) {
                continue;
            }
            let edge = nearest_edge(&display, plane, cut_f, timepoint, slab, at, radius);
            consider(
                &mut best,
                geometry.area(),
                Picked::Annotation { layer: layer.id, id: item.id, edge, name: annotation_name(&item) },
            );
        }
    }
    if best.is_some() {
        return best.map(|(_, picked)| picked);
    }
    // Annotations of other images (drawn by `PeerAnnotations`).
    let active = store.instance.get_untracked();
    let sources = store.peers.get_untracked();
    let slab = store.slab.get_untracked().max(0.5);
    let images = session.resources.workspace().layers.get_untracked();
    for image in images.iter().filter(|image| image.visible && image.instance_id != active) {
        let Some(source) = sources.iter().find(|s| s.dataset_id == image.dataset_id && s.source_revision == image.source_revision) else {
            continue;
        };
        for layer in source.layers.iter().filter(|l| session.annotation_visible_for(&image.instance_id, l.id, l.visible)) {
            for native in &layer.annotations {
                let kind = native.content().kind();
                if kind == AnnotationContentKind::Geometry {
                    continue;
                }
                let box_geometry = if let Some(AnnotationSemantic::Box3d(bounds)) = &native.semantic {
                    if native.plane.t != timepoint {
                        continue;
                    }
                    session.box_slice_geometry_for(bounds, image, plane, cut_f)
                } else {
                    None
                };
                let display = if box_geometry.is_some() { Some(native.clone()) } else { session.display_copy_for(native.clone(), image) };
                let Some(display) = display else { continue };
                let Some(geometry) = box_geometry.or_else(|| landmark_plane_geometry(&display, plane, cut_f, timepoint, slab)) else {
                    continue;
                };
                if !geometry.contains(at[0], at[1], radius) {
                    continue;
                }
                let graph = kind == AnnotationContentKind::Graph || kind == AnnotationContentKind::Box3d;
                let edge = nearest_edge(&display, plane, cut_f, timepoint, slab, at, radius);
                consider(
                    &mut best,
                    geometry.area(),
                    Picked::PeerAnnotation {
                        instance: image.instance_id.clone(),
                        layer: layer.id,
                        id: native.id,
                        edge,
                        graph,
                        name: format!("{} ({})", annotation_name(native), display_name(image)),
                    },
                );
            }
        }
    }
    best.map(|(_, picked)| picked)
}

/// The selection as one short line, e.g. "2 images" or "vessel 12 · edge e4" (tracked).
pub(in crate::app) fn summary(session: Session, selection: Selection) -> Option<String> {
    let layers = selection.pose.selection().get();
    let annotation = session.resources.annotations().selected.get();
    let mut parts = Vec::new();
    match layers.len() {
        0 => {}
        1 => {
            let name = session.resources.workspace().layers.with(|all| {
                all.iter().find(|layer| layer.instance_id == layers[0]).map(display_name)
            });
            parts.push(name.unwrap_or_else(|| layers[0].clone()));
        }
        n => parts.push(format!("{n} images")),
    }
    if let Some(id) = annotation {
        let name = session.resources.annotations().layers.with(|all| {
            all.iter().flat_map(|layer| layer.annotations.iter()).find(|item| item.id == id).map(annotation_name)
        });
        let mut text = name.unwrap_or_else(|| format!("Annotation {id}"));
        if let Some(edge) = selection.edge() {
            text.push_str(&format!(" · edge {edge}"));
        }
        parts.push(text);
    }
    (!parts.is_empty()).then(|| parts.join(" + "))
}

/// Name tooltip of the hover lookup, near the pointer.
#[component]
pub(in crate::app) fn SelectionHoverTip() -> impl IntoView {
    let Some(selection) = use_context::<Selection>() else {
        return ().into_any();
    };
    view! {
        {move || selection.tip().get().map(|tip| view! {
            <div class="selection-hover-tip" role="tooltip"
                style=format!("left:{}px;top:{}px", tip.client[0] + 14, tip.client[1] + 16)>{tip.text}</div>
        })}
    }
    .into_any()
}

/// Keeps the 2D renderer's selection outline in step with the selected image layers.
#[component]
pub(in crate::app) fn SelectionHighlightSync() -> impl IntoView {
    let session = expect_context::<Session>();
    let Some(selection) = use_context::<Selection>() else {
        return ().into_any();
    };
    let workspace = use_context::<StoredValue<crate::app::view::plane_gl_renderer::PlaneGlWorkspace, LocalStorage>>();
    Effect::new(move |_| {
        let selected = selection.pose.selection().get();
        let ids = session.resources.workspace().layers.with(|layers| {
            layers
                .iter()
                .filter(|layer| selected.contains(&layer.instance_id))
                .map(|layer| layer.layer_id)
                .collect::<Vec<_>>()
        });
        crate::app::view::plane_gl_renderer::set_selected_layers(ids);
        if let Some(workspace) = workspace {
            workspace.with_value(|workspace| workspace.request_frame());
        }
    });
    on_cleanup(|| crate::app::view::plane_gl_renderer::set_selected_layers(Vec::new()));
    ().into_any()
}
