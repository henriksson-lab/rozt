//! Workspace-scoped annotation domain service.

use crate::annotation_domain::{AnnotationCommand as RevisionCommand, AnnotationSnapshot};
use crate::app::features::annotations::{editors as annotation_editors, instance_annotations};
use crate::dataset_workspace::{DomainCommandIdentity, WorkspaceDomain};
use crate::transport::annotations::AnnotationLayer;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::RoiTableSummary;
use newvolim_scene::authoring::{Annotation, AnnotationRole};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub(in crate::app) struct AnnotationViewStyle {
    pub(in crate::app) class: String,
    pub(in crate::app) class_color: [u8; 3],
    pub(in crate::app) object_type: AnnotationRole,
    pub(in crate::app) stroke_width: Option<f64>,
    pub(in crate::app) dense_region: bool,
    pub(in crate::app) filter: Option<String>,
    pub(in crate::app) world_radius: bool,
    pub(in crate::app) radius: f64,
    pub(in crate::app) class_radii: HashMap<String, f64>,
    pub(in crate::app) filled: bool,
    pub(in crate::app) color_by_class: bool,
    pub(in crate::app) opacity: f64,
    pub(in crate::app) point_size: f64,
    pub(in crate::app) slab: f64,
}

impl Default for AnnotationViewStyle {
    fn default() -> Self {
        Self {
            class: String::new(),
            class_color: [51, 230, 255],
            object_type: AnnotationRole::Annotation,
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

#[derive(Clone)]
pub(in crate::app) enum AnnotationCommand {
    SelectTool(AnnotationTool),
    SelectObject(Option<u64>),
    ClearDraft,
    DraftGeometryChanged(Vec<[f64; 2]>),
    DraftPlaneSelected(Plane),
    BeginDraft {
        plane: Plane,
        point: [f64; 2],
    },
    AppendDraft([f64; 2]),
    TemporaryPanChanged(bool),
    ClassSelected(String),
    ClassColorChanged([u8; 3]),
    ObjectTypeSelected(AnnotationRole),
    StrokeWidthChanged(Option<f64>),
    DenseRegionChanged(bool),
    FilterChanged(Option<String>),
    WorldRadiusChanged(bool),
    RadiusChanged(f64),
    ClassRadiiRestored(HashMap<String, f64>),
    FillChanged(bool),
    ColorByClassChanged(bool),
    OpacityChanged(f64),
    PointSizeChanged(f64),
    SlabChanged(f64),
    LayersLoaded(Vec<AnnotationLayer>),
    InstanceSelected(String),
    EditorSelected(usize),
    VisibilityRestored(HashMap<String, bool>),
    LoadingChanged(bool),
    LoadingProgressChanged(Option<usize>),
    RoiTablesLoaded(Vec<RoiTableSummary>),
    LayerSelected(Option<u64>),
    LandmarkNameChanged(String),
    LandmarkTypeChanged(String),
    LandmarkPickStateChanged(bool),
    LandmarkPickAdvanced(u64),
    CreationStateChanged(bool),
    QueueRestored(Vec<Annotation>),
    UndoHistoryRestored(Vec<(u64, Vec<Annotation>)>),
    StylesRestored(HashMap<u64, AnnotationViewStyle>),
    DraftPointSampled([f64; 2]),
    DraftEndpointMoved([f64; 2]),
    ClassRadiusChanged {
        class: String,
        radius: f64,
    },
    LayerUpserted(AnnotationLayer),
    LayerRemoved(u64),
    LayerSaveTargetChanged {
        layer: u64,
        target: String,
    },
    LayerVisibilityChanged {
        layer: u64,
        visible: bool,
    },
    AnnotationAdded {
        layer: u64,
        annotation: Annotation,
    },
    AnnotationReplaced {
        layer: u64,
        annotation: Annotation,
    },
    AnnotationRemoved {
        layer: u64,
        annotation: u64,
    },
    LayerSaved {
        layer: u64,
        generation: u64,
    },
    EditorTargetChanged {
        index: usize,
        target: annotation_editors::EditorTarget,
    },
    EditorMemoryChanged {
        index: usize,
        memory: annotation_editors::EditorMemory,
    },
    VisibilityEntryChanged {
        key: String,
        visible: bool,
    },
    PeerSourceUpserted(instance_annotations::AnnotationDatasetSource),
    PeerSourcesRefreshed(Vec<instance_annotations::AnnotationDatasetSource>),
    PeerLayerUpserted {
        dataset: String,
        layer: AnnotationLayer,
    },
    PeerLayerRemoved {
        dataset: String,
        layer: u64,
    },
    AnnotationQueued(Annotation),
    UndoRemembered {
        layer: u64,
        rows: Vec<Annotation>,
    },
    UndoPopped,
    UndoLayerRemoved(u64),
    StyleChanged {
        layer: u64,
        style: AnnotationViewStyle,
    },
    StyleColorChanged {
        layer: u64,
        color: [u8; 3],
    },
    StyleEnsured {
        layer: u64,
        style: AnnotationViewStyle,
    },
    StyleRemoved(u64),
}

#[derive(Clone, Copy)]
pub(in crate::app) struct AnnotationDomainStore {
    /// Immutable authority: an annotation store is itself an authority-bound dispatcher and is
    /// never rebound to another dataset tab.
    authority: StoredValue<DomainCommandIdentity>,
    pub tool: ReadSignal<AnnotationTool>,
    write_tool: WriteSignal<AnnotationTool>,
    pub temporary_pan: ReadSignal<bool>,
    write_temporary_pan: WriteSignal<bool>,
    pub class: ReadSignal<String>,
    write_class: WriteSignal<String>,
    pub class_color: ReadSignal<[u8; 3]>,
    write_class_color: WriteSignal<[u8; 3]>,
    pub object_type: ReadSignal<AnnotationRole>,
    write_object_type: WriteSignal<AnnotationRole>,
    pub stroke_width: ReadSignal<Option<f64>>,
    write_stroke_width: WriteSignal<Option<f64>>,
    pub dense_region: ReadSignal<bool>,
    write_dense_region: WriteSignal<bool>,
    pub filter: ReadSignal<Option<String>>,
    write_filter: WriteSignal<Option<String>>,
    pub world_radius: ReadSignal<bool>,
    write_world_radius: WriteSignal<bool>,
    pub radius: ReadSignal<f64>,
    write_radius: WriteSignal<f64>,
    pub class_radii: ReadSignal<HashMap<String, f64>>,
    write_class_radii: WriteSignal<HashMap<String, f64>>,
    pub selected: ReadSignal<Option<u64>>,
    write_selected: WriteSignal<Option<u64>>,
    pub filled: ReadSignal<bool>,
    write_filled: WriteSignal<bool>,
    pub color_by_class: ReadSignal<bool>,
    write_color_by_class: WriteSignal<bool>,
    pub opacity: ReadSignal<f64>,
    write_opacity: WriteSignal<f64>,
    pub point_size: ReadSignal<f64>,
    write_point_size: WriteSignal<f64>,
    pub slab: ReadSignal<f64>,
    write_slab: WriteSignal<f64>,
    pub draft: ReadSignal<Vec<[f64; 2]>>,
    write_draft: WriteSignal<Vec<[f64; 2]>>,
    pub draft_plane: ReadSignal<Plane>,
    write_draft_plane: WriteSignal<Plane>,
    pub layers: ReadSignal<Vec<AnnotationLayer>>,
    write_layers: WriteSignal<Vec<AnnotationLayer>>,
    pub instance: ReadSignal<String>,
    write_instance: WriteSignal<String>,
    pub editor_active: ReadSignal<usize>,
    write_editor_active: WriteSignal<usize>,
    pub editor_targets: ReadSignal<[annotation_editors::EditorTarget; 2]>,
    write_editor_targets: WriteSignal<[annotation_editors::EditorTarget; 2]>,
    editor_memories: StoredValue<[annotation_editors::EditorMemory; 2]>,
    pub visibility: ReadSignal<HashMap<String, bool>>,
    write_visibility: WriteSignal<HashMap<String, bool>>,
    pub peers: ReadSignal<Vec<instance_annotations::AnnotationDatasetSource>>,
    write_peers: WriteSignal<Vec<instance_annotations::AnnotationDatasetSource>>,
    pub loading: ReadSignal<bool>,
    write_loading: WriteSignal<bool>,
    pub loading_count: ReadSignal<Option<usize>>,
    write_loading_count: WriteSignal<Option<usize>>,
    pub roi_tables: ReadSignal<Vec<RoiTableSummary>>,
    write_roi_tables: WriteSignal<Vec<RoiTableSummary>>,
    pub layer: ReadSignal<Option<u64>>,
    write_layer: WriteSignal<Option<u64>>,
    pub landmark_next_name: ReadSignal<String>,
    write_landmark_next_name: WriteSignal<String>,
    pub landmark_type: ReadSignal<String>,
    write_landmark_type: WriteSignal<String>,
    pub landmark_pick_inflight: ReadSignal<bool>,
    write_landmark_pick_inflight: WriteSignal<bool>,
    landmark_pick_generation: StoredValue<u64>,
    create_inflight: StoredValue<bool>,
    queued: StoredValue<Vec<Annotation>>,
    undo: StoredValue<Vec<(u64, Vec<Annotation>)>>,
    styles: StoredValue<HashMap<u64, AnnotationViewStyle>>,
    layer_edits: StoredValue<AnnotationSnapshot>,
}

impl AnnotationDomainStore {
    pub fn new(authority: DomainCommandIdentity) -> Self {
        let (tool, write_tool) = signal(AnnotationTool::Pan);
        let (selected, write_selected) = signal(None);
        let (draft, write_draft) = signal(Vec::new());
        let (draft_plane, write_draft_plane) = signal(Plane::Xy);
        let (temporary_pan, write_temporary_pan) = signal(false);
        let (class, write_class) = signal(String::new());
        let (class_color, write_class_color) = signal([51, 230, 255]);
        let (object_type, write_object_type) = signal(AnnotationRole::Annotation);
        let (stroke_width, write_stroke_width) = signal(None);
        let (dense_region, write_dense_region) = signal(false);
        let (filter, write_filter) = signal(None);
        let (world_radius, write_world_radius) = signal(false);
        let (radius, write_radius) = signal(20.0);
        let (class_radii, write_class_radii) = signal(HashMap::new());
        let (filled, write_filled) = signal(false);
        let (color_by_class, write_color_by_class) = signal(false);
        let (opacity, write_opacity) = signal(0.95);
        let (point_size, write_point_size) = signal(11.0);
        let (slab, write_slab) = signal(8.0);
        let (layers, write_layers) = signal(Vec::new());
        let (instance, write_instance) = signal("primary".into());
        let (editor_active, write_editor_active) = signal(1);
        let (editor_targets, write_editor_targets) =
            signal(std::array::from_fn(|_| Default::default()));
        let (visibility, write_visibility) = signal(HashMap::new());
        let (peers, write_peers) = signal(Vec::new());
        let (loading, write_loading) = signal(false);
        let (loading_count, write_loading_count) = signal(None);
        let (roi_tables, write_roi_tables) = signal(Vec::new());
        let (layer, write_layer) = signal(None);
        let (landmark_next_name, write_landmark_next_name) = signal(String::new());
        let (landmark_type, write_landmark_type) = signal(String::new());
        let (landmark_pick_inflight, write_landmark_pick_inflight) = signal(false);
        Self {
            authority: StoredValue::new(authority),
            tool,
            write_tool,
            temporary_pan,
            write_temporary_pan,
            class,
            write_class,
            class_color,
            write_class_color,
            object_type,
            write_object_type,
            stroke_width,
            write_stroke_width,
            dense_region,
            write_dense_region,
            filter,
            write_filter,
            world_radius,
            write_world_radius,
            radius,
            write_radius,
            class_radii,
            write_class_radii,
            selected,
            write_selected,
            filled,
            write_filled,
            color_by_class,
            write_color_by_class,
            opacity,
            write_opacity,
            point_size,
            write_point_size,
            slab,
            write_slab,
            draft,
            write_draft,
            draft_plane,
            write_draft_plane,
            layers,
            write_layers,
            instance,
            write_instance,
            editor_active,
            write_editor_active,
            editor_targets,
            write_editor_targets,
            editor_memories: StoredValue::new(std::array::from_fn(|_| Default::default())),
            visibility,
            write_visibility,
            peers,
            write_peers,
            loading,
            write_loading,
            loading_count,
            write_loading_count,
            roi_tables,
            write_roi_tables,
            layer,
            write_layer,
            landmark_next_name,
            write_landmark_next_name,
            landmark_type,
            write_landmark_type,
            landmark_pick_inflight,
            write_landmark_pick_inflight,
            landmark_pick_generation: StoredValue::new(0),
            create_inflight: StoredValue::new(false),
            queued: StoredValue::new(Vec::new()),
            undo: StoredValue::new(Vec::new()),
            styles: StoredValue::new(HashMap::new()),
            layer_edits: StoredValue::new(AnnotationSnapshot::default()),
        }
    }

    pub fn dispatch(self, command: AnnotationCommand) {
        debug_assert_eq!(
            self.authority.get_value().domain,
            WorkspaceDomain::Annotation
        );
        match command {
            AnnotationCommand::SelectTool(tool) => self.write_tool.set(tool),
            AnnotationCommand::SelectObject(id) => self.write_selected.set(id),
            AnnotationCommand::ClearDraft => self.write_draft.set(Vec::new()),
            AnnotationCommand::DraftGeometryChanged(points) => self.write_draft.set(points),
            AnnotationCommand::DraftPlaneSelected(plane) => self.write_draft_plane.set(plane),
            AnnotationCommand::BeginDraft { plane, point } => {
                self.write_draft_plane.set(plane);
                self.write_draft.set(vec![point]);
            }
            AnnotationCommand::AppendDraft(point) => {
                self.write_draft.update(|draft| draft.push(point))
            }
            AnnotationCommand::TemporaryPanChanged(v) => self.write_temporary_pan.set(v),
            AnnotationCommand::ClassSelected(v) => self.write_class.set(v),
            AnnotationCommand::ClassColorChanged(v) => self.write_class_color.set(v),
            AnnotationCommand::ObjectTypeSelected(v) => self.write_object_type.set(v),
            AnnotationCommand::StrokeWidthChanged(v) => self.write_stroke_width.set(v),
            AnnotationCommand::DenseRegionChanged(v) => self.write_dense_region.set(v),
            AnnotationCommand::FilterChanged(v) => self.write_filter.set(v),
            AnnotationCommand::WorldRadiusChanged(v) => self.write_world_radius.set(v),
            AnnotationCommand::RadiusChanged(v) => self.write_radius.set(v),
            AnnotationCommand::ClassRadiiRestored(v) => self.write_class_radii.set(v),
            AnnotationCommand::FillChanged(v) => self.write_filled.set(v),
            AnnotationCommand::ColorByClassChanged(v) => self.write_color_by_class.set(v),
            AnnotationCommand::OpacityChanged(v) => self.write_opacity.set(v),
            AnnotationCommand::PointSizeChanged(v) => self.write_point_size.set(v),
            AnnotationCommand::SlabChanged(v) => self.write_slab.set(v),
            AnnotationCommand::LayersLoaded(v) => self.write_layers.set(v),
            AnnotationCommand::InstanceSelected(v) => self.write_instance.set(v),
            AnnotationCommand::EditorSelected(v) => self.write_editor_active.set(v),
            AnnotationCommand::VisibilityRestored(v) => self.write_visibility.set(v),
            AnnotationCommand::LoadingChanged(v) => self.write_loading.set(v),
            AnnotationCommand::LoadingProgressChanged(v) => self.write_loading_count.set(v),
            AnnotationCommand::RoiTablesLoaded(v) => self.write_roi_tables.set(v),
            AnnotationCommand::LayerSelected(v) => self.write_layer.set(v),
            AnnotationCommand::LandmarkNameChanged(v) => self.write_landmark_next_name.set(v),
            AnnotationCommand::LandmarkTypeChanged(v) => self.write_landmark_type.set(v),
            AnnotationCommand::LandmarkPickStateChanged(v) => {
                self.write_landmark_pick_inflight.set(v)
            }
            AnnotationCommand::LandmarkPickAdvanced(v) => {
                self.landmark_pick_generation.set_value(v)
            }
            AnnotationCommand::CreationStateChanged(v) => self.create_inflight.set_value(v),
            AnnotationCommand::QueueRestored(v) => self.queued.set_value(v),
            AnnotationCommand::UndoHistoryRestored(v) => self.undo.set_value(v),
            AnnotationCommand::StylesRestored(v) => self.styles.set_value(v),
            AnnotationCommand::DraftPointSampled(point) => self.write_draft.update(|points| {
                if points
                    .last()
                    .is_none_or(|last| (last[0] - point[0]).hypot(last[1] - point[1]) >= 0.5)
                {
                    points.push(point);
                }
            }),
            AnnotationCommand::DraftEndpointMoved(point) => self.write_draft.update(|points| {
                if points.len() == 2 {
                    points[1] = point;
                }
            }),
            AnnotationCommand::ClassRadiusChanged { class, radius } => {
                self.write_class_radii.update(|radii| {
                    radii.insert(class, radius);
                })
            }
            AnnotationCommand::LayerUpserted(layer) => self.write_layers.update(|layers| {
                if let Some(existing) = layers.iter_mut().find(|item| item.id == layer.id) {
                    *existing = layer;
                } else {
                    layers.push(layer);
                }
            }),
            AnnotationCommand::LayerRemoved(id) => {
                self.write_layers
                    .update(|layers| layers.retain(|layer| layer.id != id));
                self.layer_edits.update_value(|state| {
                    *state = state.apply(RevisionCommand::Removed { layer: id });
                });
            }
            AnnotationCommand::LayerSaveTargetChanged { layer, target } => {
                self.write_layers.update(|layers| {
                    if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                        item.save_target = target;
                    }
                })
            }
            AnnotationCommand::LayerVisibilityChanged { layer, visible } => {
                self.write_layers.update(|layers| {
                    if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                        item.visible = visible;
                    }
                })
            }
            AnnotationCommand::AnnotationAdded { layer, annotation } => {
                self.write_layers.update(|layers| {
                    if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                        item.annotations.push(annotation);
                        item.dirty = true;
                    }
                })
            }
            AnnotationCommand::AnnotationReplaced { layer, annotation } => {
                self.write_layers.update(|layers| {
                    if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                        if let Some(existing) = item
                            .annotations
                            .iter_mut()
                            .find(|existing| existing.id == annotation.id)
                        {
                            *existing = annotation;
                        }
                        item.dirty = true;
                    }
                })
            }
            AnnotationCommand::AnnotationRemoved { layer, annotation } => {
                self.write_layers.update(|layers| {
                    if let Some(item) = layers.iter_mut().find(|item| item.id == layer) {
                        item.annotations.retain(|item| item.id != annotation);
                        item.dirty = true;
                    }
                })
            }
            AnnotationCommand::LayerSaved {
                layer: id,
                generation,
            } => self.write_layers.update(|layers| {
                if self
                    .layer_edits
                    .with_value(|state| state.accepts_save(id, generation))
                {
                    if let Some(layer) = layers.iter_mut().find(|layer| layer.id == id) {
                        layer.dirty = false;
                    }
                }
            }),
            AnnotationCommand::EditorTargetChanged { index, target } => {
                self.write_editor_targets.update(|slots| {
                    if let Some(slot) = slots.get_mut(index) {
                        *slot = target;
                    }
                })
            }
            AnnotationCommand::EditorMemoryChanged { index, memory } => {
                self.editor_memories.update_value(|slots| {
                    if let Some(slot) = slots.get_mut(index) {
                        *slot = memory;
                    }
                })
            }
            AnnotationCommand::VisibilityEntryChanged { key, visible } => {
                self.write_visibility.update(|entries| {
                    entries.insert(key, visible);
                })
            }
            AnnotationCommand::PeerSourceUpserted(source) => self.write_peers.update(|sources| {
                if let Some(existing) = sources.iter_mut().find(|existing| {
                    existing.dataset_id == source.dataset_id
                        && existing.source_revision == source.source_revision
                }) {
                    *existing = source;
                } else {
                    sources.push(source);
                }
            }),
            AnnotationCommand::PeerSourcesRefreshed(mut incoming) => {
                self.write_peers.update(|held| {
                    for source in &mut incoming {
                        if let Some(old) = held.iter().find(|old| {
                            old.dataset_id == source.dataset_id
                                && old.source_revision == source.source_revision
                        }) {
                            for dirty in old.layers.iter().filter(|layer| layer.dirty) {
                                if let Some(layer) =
                                    source.layers.iter_mut().find(|layer| layer.id == dirty.id)
                                {
                                    if !layer.dirty {
                                        *layer = dirty.clone();
                                    }
                                } else {
                                    source.layers.push(dirty.clone());
                                }
                            }
                        }
                    }
                    *held = incoming;
                });
            }
            AnnotationCommand::PeerLayerUpserted { dataset, layer } => {
                self.write_peers.update(|sources| {
                    if let Some(source) = sources
                        .iter_mut()
                        .find(|source| source.dataset_id == dataset)
                    {
                        if let Some(existing) =
                            source.layers.iter_mut().find(|item| item.id == layer.id)
                        {
                            *existing = layer;
                        } else {
                            source.layers.push(layer);
                        }
                    }
                })
            }
            AnnotationCommand::PeerLayerRemoved { dataset, layer } => {
                self.write_peers.update(|sources| {
                    if let Some(source) = sources
                        .iter_mut()
                        .find(|source| source.dataset_id == dataset)
                    {
                        source.layers.retain(|item| item.id != layer);
                    }
                })
            }
            AnnotationCommand::AnnotationQueued(annotation) => {
                self.queued.update_value(|queue| queue.push(annotation))
            }
            AnnotationCommand::UndoRemembered { layer, rows } => {
                self.undo.update_value(|history| {
                    history.push((layer, rows));
                    if history.len() > 50 {
                        history.remove(0);
                    }
                })
            }
            AnnotationCommand::UndoPopped => {
                self.undo.update_value(|history| {
                    history.pop();
                });
            }
            AnnotationCommand::UndoLayerRemoved(layer) => self
                .undo
                .update_value(|history| history.retain(|(id, _)| *id != layer)),
            AnnotationCommand::StyleChanged { layer, style } => {
                self.styles.update_value(|styles| {
                    styles.insert(layer, style);
                });
            }
            AnnotationCommand::StyleColorChanged { layer, color } => {
                self.styles.update_value(|styles| {
                    styles.entry(layer).or_default().class_color = color;
                })
            }
            AnnotationCommand::StyleEnsured { layer, style } => {
                self.styles.update_value(|styles| {
                    styles.entry(layer).or_insert(style);
                });
            }
            AnnotationCommand::StyleRemoved(layer) => {
                self.styles.update_value(|styles| {
                    styles.remove(&layer);
                });
            }
        }
    }

    pub fn identity(self) -> DomainCommandIdentity {
        self.authority.get_value()
    }

    pub fn sample_draft_point(self, point: [f64; 2]) {
        self.dispatch(AnnotationCommand::DraftPointSampled(point));
    }
    pub fn select_draft_plane(self, plane: Plane) {
        self.dispatch(AnnotationCommand::DraftPlaneSelected(plane));
    }
    pub fn change_draft_geometry(self, points: Vec<[f64; 2]>) {
        self.dispatch(AnnotationCommand::DraftGeometryChanged(points));
    }
    pub fn move_draft_endpoint(self, point: [f64; 2]) {
        self.dispatch(AnnotationCommand::DraftEndpointMoved(point));
    }

    pub fn change_temporary_pan(self, value: bool) {
        self.dispatch(AnnotationCommand::TemporaryPanChanged(value));
    }
    pub fn select_class(self, value: String) {
        self.dispatch(AnnotationCommand::ClassSelected(value));
    }
    pub fn change_class_color(self, value: [u8; 3]) {
        self.dispatch(AnnotationCommand::ClassColorChanged(value));
    }
    pub fn select_object_type(self, value: AnnotationRole) {
        self.dispatch(AnnotationCommand::ObjectTypeSelected(value));
    }
    pub fn change_stroke_width(self, value: Option<f64>) {
        self.dispatch(AnnotationCommand::StrokeWidthChanged(value));
    }
    pub fn change_dense_region(self, value: bool) {
        self.dispatch(AnnotationCommand::DenseRegionChanged(value));
    }
    pub fn change_filter(self, value: Option<String>) {
        self.dispatch(AnnotationCommand::FilterChanged(value));
    }
    pub fn change_world_radius_mode(self, value: bool) {
        self.dispatch(AnnotationCommand::WorldRadiusChanged(value));
    }
    pub fn change_radius(self, value: f64) {
        self.dispatch(AnnotationCommand::RadiusChanged(value));
    }
    pub fn change_class_radius(self, class: String, radius: f64) {
        self.dispatch(AnnotationCommand::ClassRadiusChanged { class, radius });
    }
    pub fn restore_class_radii(self, value: HashMap<String, f64>) {
        self.dispatch(AnnotationCommand::ClassRadiiRestored(value));
    }
    pub fn change_fill(self, value: bool) {
        self.dispatch(AnnotationCommand::FillChanged(value));
    }
    pub fn change_color_by_class(self, value: bool) {
        self.dispatch(AnnotationCommand::ColorByClassChanged(value));
    }
    pub fn change_opacity(self, value: f64) {
        self.dispatch(AnnotationCommand::OpacityChanged(value));
    }
    pub fn change_point_size(self, value: f64) {
        self.dispatch(AnnotationCommand::PointSizeChanged(value));
    }
    pub fn change_slab(self, value: f64) {
        self.dispatch(AnnotationCommand::SlabChanged(value));
    }
    pub fn load_layers(self, value: Vec<AnnotationLayer>) {
        self.dispatch(AnnotationCommand::LayersLoaded(value));
    }
    pub fn upsert_layer(self, layer: AnnotationLayer) {
        self.dispatch(AnnotationCommand::LayerUpserted(layer));
    }
    pub fn remove_layer(self, layer: u64) {
        self.dispatch(AnnotationCommand::LayerRemoved(layer));
    }
    pub fn change_layer_save_target(self, layer: u64, target: String) {
        self.dispatch(AnnotationCommand::LayerSaveTargetChanged { layer, target });
    }
    pub fn change_layer_visibility(self, layer: u64, visible: bool) {
        self.dispatch(AnnotationCommand::LayerVisibilityChanged { layer, visible });
    }
    pub fn add_annotation(self, layer: u64, annotation: Annotation) {
        self.bump_layer_edit_generation(layer);
        self.dispatch(AnnotationCommand::AnnotationAdded { layer, annotation });
    }
    pub fn commit_annotation_edit(self, layer: u64, annotation: Annotation) {
        self.bump_layer_edit_generation(layer);
        self.dispatch(AnnotationCommand::AnnotationReplaced { layer, annotation });
    }
    pub fn remove_annotation(self, layer: u64, annotation: u64) {
        self.bump_layer_edit_generation(layer);
        self.dispatch(AnnotationCommand::AnnotationRemoved { layer, annotation });
    }
    fn bump_layer_edit_generation(self, layer: u64) {
        self.layer_edits.update_value(|state| {
            *state = state.apply(RevisionCommand::Edited { layer });
        });
    }
    pub fn layer_edit_generation(self, layer: u64) -> u64 {
        self.layer_edits.with_value(|state| state.revision(layer))
    }
    pub fn mark_layer_saved(self, layer: u64, generation: u64) {
        self.layer_edits.update_value(|state| {
            *state = state.apply(RevisionCommand::SaveCompleted {
                layer,
                revision: generation,
            });
        });
        self.dispatch(AnnotationCommand::LayerSaved { layer, generation });
    }
    pub fn select_instance(self, value: String) {
        self.dispatch(AnnotationCommand::InstanceSelected(value));
    }
    pub fn select_editor(self, value: usize) {
        self.dispatch(AnnotationCommand::EditorSelected(value));
    }
    pub fn change_editor_target(self, index: usize, target: annotation_editors::EditorTarget) {
        self.dispatch(AnnotationCommand::EditorTargetChanged { index, target });
    }
    pub fn bump_landmark_pick_generation(self) -> u64 {
        let next = self.landmark_pick_generation.get_value().wrapping_add(1);
        self.dispatch(AnnotationCommand::LandmarkPickAdvanced(next));
        next
    }
    pub fn editor_memories(self) -> [annotation_editors::EditorMemory; 2] {
        self.editor_memories.get_value()
    }
    pub fn change_editor_memory(self, index: usize, memory: annotation_editors::EditorMemory) {
        self.dispatch(AnnotationCommand::EditorMemoryChanged { index, memory });
    }
    pub fn restore_visibility(self, value: HashMap<String, bool>) {
        self.dispatch(AnnotationCommand::VisibilityRestored(value));
    }
    pub fn change_visibility_entry(self, key: String, visible: bool) {
        self.dispatch(AnnotationCommand::VisibilityEntryChanged { key, visible });
    }
    pub fn upsert_peer_source(self, source: instance_annotations::AnnotationDatasetSource) {
        self.dispatch(AnnotationCommand::PeerSourceUpserted(source));
    }
    pub fn refresh_peer_sources(self, sources: Vec<instance_annotations::AnnotationDatasetSource>) {
        self.dispatch(AnnotationCommand::PeerSourcesRefreshed(sources));
    }
    pub fn upsert_peer_layer(self, dataset: String, layer: AnnotationLayer) {
        self.dispatch(AnnotationCommand::PeerLayerUpserted { dataset, layer });
    }
    pub fn remove_peer_layer(self, dataset: String, layer: u64) {
        self.dispatch(AnnotationCommand::PeerLayerRemoved { dataset, layer });
    }
    pub fn change_loading_state(self, value: bool) {
        self.dispatch(AnnotationCommand::LoadingChanged(value));
    }
    pub fn change_loading_progress(self, value: Option<usize>) {
        self.dispatch(AnnotationCommand::LoadingProgressChanged(value));
    }
    pub fn load_roi_tables(self, value: Vec<RoiTableSummary>) {
        self.dispatch(AnnotationCommand::RoiTablesLoaded(value));
    }
    pub fn select_layer(self, value: Option<u64>) {
        self.dispatch(AnnotationCommand::LayerSelected(value));
    }
    pub fn change_landmark_next_name(self, value: String) {
        self.dispatch(AnnotationCommand::LandmarkNameChanged(value));
    }
    pub fn change_landmark_type(self, value: String) {
        self.dispatch(AnnotationCommand::LandmarkTypeChanged(value));
    }
    pub fn change_landmark_pick_state(self, value: bool) {
        self.dispatch(AnnotationCommand::LandmarkPickStateChanged(value));
    }
    pub fn landmark_pick_generation(self) -> u64 {
        self.landmark_pick_generation.get_value()
    }
    pub fn create_inflight(self) -> bool {
        self.create_inflight.get_value()
    }
    pub fn change_creation_state(self, value: bool) {
        self.dispatch(AnnotationCommand::CreationStateChanged(value));
    }
    pub fn queued(self) -> Vec<Annotation> {
        self.queued.get_value()
    }
    pub fn restore_queued_annotations(self, value: Vec<Annotation>) {
        self.dispatch(AnnotationCommand::QueueRestored(value));
    }
    pub fn queue_annotation(self, annotation: Annotation) {
        self.dispatch(AnnotationCommand::AnnotationQueued(annotation));
    }
    pub fn undo(self) -> Vec<(u64, Vec<Annotation>)> {
        self.undo.get_value()
    }
    pub fn restore_undo_history(self, value: Vec<(u64, Vec<Annotation>)>) {
        self.dispatch(AnnotationCommand::UndoHistoryRestored(value));
    }
    pub fn remember_undo(self, layer: u64, rows: Vec<Annotation>) {
        self.dispatch(AnnotationCommand::UndoRemembered { layer, rows });
    }
    pub fn pop_undo(self) {
        self.dispatch(AnnotationCommand::UndoPopped);
    }
    pub fn remove_layer_undo(self, layer: u64) {
        self.dispatch(AnnotationCommand::UndoLayerRemoved(layer));
    }
    pub fn styles(self) -> HashMap<u64, AnnotationViewStyle> {
        self.styles.get_value()
    }
    pub fn restore_styles(self, value: HashMap<u64, AnnotationViewStyle>) {
        self.dispatch(AnnotationCommand::StylesRestored(value));
    }
    pub fn change_style(self, layer: u64, style: AnnotationViewStyle) {
        self.dispatch(AnnotationCommand::StyleChanged { layer, style });
    }
    pub fn change_style_color(self, layer: u64, color: [u8; 3]) {
        self.dispatch(AnnotationCommand::StyleColorChanged { layer, color });
    }
    pub fn ensure_style(self, layer: u64, style: AnnotationViewStyle) {
        self.dispatch(AnnotationCommand::StyleEnsured { layer, style });
    }
    pub fn remove_style(self, layer: u64) {
        self.dispatch(AnnotationCommand::StyleRemoved(layer));
    }
}
