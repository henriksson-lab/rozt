//! Measurement, gating and object-review domain service.

use crate::api::{ObjectOverlayRequest, PerPlane, SelectedLabel3dRequest};
use crate::app::feature_store::{FeatureEffects, LayerId};
use crate::app::features::measurements::object_ui_state::ObjectContextMenu;
use crate::app::{
    Arc, DatasetTabId, FeatureCommand, FrameGate, GateClause, GateEditorState, GatePlotKind,
    GatePlotResponse, GatePlotSpec, HashMap, LabelPaintConflictPolicy, LineProfileResponse,
    MeasurementLut, MeasurementUiState, ObjectManifestSnapshot, ObjectPresentation, ObjectRuntime,
    ObjectUiState, Plane, ProofTool, ProofreadState, SeedSide, TrackGate, TrackStat,
};
use crate::measurement_gate::{accepts_completion, apply_gate_command, GateCommand};
use leptos::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct LineProfileView {
    pub(in crate::app) plane: crate::api::OrthogonalPlane,
    pub(in crate::app) line: [[f64; 2]; 2],
    pub(in crate::app) level: u32,
    pub(in crate::app) response: Option<crate::api::LineProfileResponse>,
    pub(in crate::app) loading: bool,
    pub(in crate::app) error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectMarkerCacheKey {
    pub tab: DatasetTabId,
    pub overlays: Vec<ObjectOverlayRequest>,
    pub selected_labels: Vec<SelectedLabel3dRequest>,
    pub budget: usize,
    pub presentation_revision: u64,
}

#[derive(Clone, Copy)]
pub(in crate::app) struct MeasurementTableStore(RwSignal<Vec<MeasurementUiState>>);

impl MeasurementTableStore {
    fn new() -> Self {
        Self(RwSignal::new(Vec::new()))
    }
    pub fn get(self) -> Vec<MeasurementUiState> {
        self.0.get()
    }
    pub fn get_untracked(self) -> Vec<MeasurementUiState> {
        self.0.get_untracked()
    }
    fn reconcile_discovery(self, tables: Vec<MeasurementUiState>) {
        self.0.set(tables);
    }
    fn update(self, edit: impl FnOnce(&mut Vec<MeasurementUiState>)) {
        self.0.update(edit);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ObjectLayerAuthorities {
    order: Vec<LayerId>,
    manifests: HashMap<LayerId, ObjectManifestSnapshot>,
    runtimes: HashMap<LayerId, ObjectRuntime>,
    presentations: HashMap<LayerId, ObjectPresentation>,
}

impl ObjectLayerAuthorities {
    fn from_joined(layers: Vec<ObjectUiState>) -> Self {
        let mut state = Self::default();
        for layer in layers {
            let (manifest, runtime, presentation) = layer.into_domains();
            let id = manifest.id.clone();
            state.order.push(id.clone());
            state.manifests.insert(id.clone(), manifest);
            state.runtimes.insert(id.clone(), runtime);
            state.presentations.insert(id, presentation);
        }
        state
    }
    fn joined(&self) -> Vec<ObjectUiState> {
        self.order
            .iter()
            .filter_map(|id| {
                Some(ObjectUiState::join(
                    self.manifests.get(id)?.clone(),
                    self.runtimes.get(id)?.clone(),
                    self.presentations.get(id)?.clone(),
                ))
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct ObjectLayerStore(RwSignal<ObjectLayerAuthorities>);

impl ObjectLayerStore {
    fn new() -> Self {
        Self(RwSignal::new(ObjectLayerAuthorities::default()))
    }
    pub fn get(self) -> Vec<ObjectUiState> {
        self.0.get().joined()
    }
    pub fn get_untracked(self) -> Vec<ObjectUiState> {
        self.0.get_untracked().joined()
    }
    fn reconcile_discovery(self, layers: Vec<ObjectUiState>) {
        self.0.set(ObjectLayerAuthorities::from_joined(layers));
    }
    pub fn with<T>(self, read: impl FnOnce(&Vec<ObjectUiState>) -> T) -> T {
        let layers = self.get();
        read(&layers)
    }
    fn update_runtime(
        self,
        layer: &LayerId,
        edit: impl FnOnce(&ObjectManifestSnapshot, &mut ObjectRuntime),
    ) {
        self.0.update(|state| {
            if let (Some(manifest), Some(runtime)) =
                (state.manifests.get(layer), state.runtimes.get_mut(layer))
            {
                edit(manifest, runtime)
            }
        });
    }
    fn update_presentation(self, layer: &LayerId, edit: impl FnOnce(&mut ObjectPresentation)) {
        self.0.update(|state| {
            if let Some(value) = state.presentations.get_mut(layer) {
                edit(value)
            }
        });
    }
    fn update_all_presentations(self, mut edit: impl FnMut(&LayerId, &mut ObjectPresentation)) {
        self.0.update(|state| {
            for id in state.order.clone() {
                if let Some(value) = state.presentations.get_mut(&id) {
                    edit(&id, value);
                }
            }
        });
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct MeasurementDomainStore {
    object_layers: ObjectLayerStore,
    measurement_tables: MeasurementTableStore,
    object_drawn_counts: RwSignal<[HashMap<String, usize>; 3]>,
    gate_editor: RwSignal<Option<GateEditorState>>,
    gate_polygon_draft: RwSignal<Vec<[f64; 2]>>,
    object_context_menu: RwSignal<Option<ObjectContextMenu>>,
    proofread: RwSignal<ProofreadState>,
    review_undo_toast: RwSignal<Option<(String, u64)>>,
    feature_loading: RwSignal<bool>,
    feature_generation: RwSignal<u64>,
    /// Changes when object-table content/discovery is replaced, never for presentation edits.
    object_content_revision: RwSignal<u64>,
    object_presentation_revision: RwSignal<u64>,
    pending_feature_effects: StoredValue<FeatureEffects>,
    feature_effect_scheduled: StoredValue<bool>,
    object_query_generations: StoredValue<HashMap<String, u64>>,
    last_plane_object_bounds: StoredValue<PerPlane<Option<[f64; 6]>>>,
    last_overlay_key: StoredValue<Option<(Vec<ObjectOverlayRequest>, u64)>>,
    object_marker_cache: StoredValue<
        Option<(
            ObjectMarkerCacheKey,
            Arc<newvolim_residency::points::MarkerSet>,
        )>,
    >,
    object_marker_stats: RwSignal<Option<(u64, u64)>>,
    line_profile: RwSignal<Option<LineProfileView>>,
    profile_normalize: RwSignal<bool>,
    profile_generation: StoredValue<u64>,
    gate_generation: StoredValue<u64>,
    gate_abort: StoredValue<Option<web_sys::AbortController>>,
}

pub(in crate::app) enum ProofreadTransition {
    ToolSelected(Option<ProofTool>),
    MessageFinished(String),
    TargetSelected {
        layer: LayerId,
        id: Option<u64>,
        has_map: bool,
    },
    FragmentCountResolved {
        layer: LayerId,
        id: u64,
        count: usize,
    },
    MergeSourceSelected(u64),
    MergeSourceCleared,
    SplitSeedAdded {
        segment: u64,
        xyz: [u32; 3],
        first: bool,
    },
    LayerSelected {
        layer: LayerId,
    },
    SplitReset {
        message: Option<String>,
    },
    OperationStarted(Option<String>),
    SideSelected(SeedSide),
    BrushDiameterSet(f64),
    PaintLockSet(bool),
    PaintConflictSet(LabelPaintConflictPolicy),
    SelectionCleared,
}

pub(in crate::app) enum GateTransition {
    Open(GateEditorState),
    Close,
    RequestStarted {
        generation: u64,
        abort: Option<web_sys::AbortController>,
    },
    RequestFinished {
        generation: u64,
        result: Result<GatePlotResponse, String>,
    },
    RequestScheduled(u64),
    KindSelected(GatePlotKind),
    AxisSelected {
        axis: usize,
        column: String,
    },
    ColorSelected(Option<String>),
    LutSelected(MeasurementLut),
    FrameAdvanced(u32),
    RangeSet {
        endpoint: usize,
        value: f64,
        additive: bool,
    },
    PolygonSet {
        vertices: Vec<[f64; 2]>,
        additive: bool,
    },
    ClauseRemoved(usize),
    FrameScopeSet {
        current: bool,
        timepoint: u32,
    },
    TrackGateAdded {
        column: String,
        stat: TrackStat,
        min: f64,
        max: f64,
    },
}

pub(in crate::app) enum ProfileTransition {
    Open(LineProfileView),
    Close,
    RequestStarted {
        generation: u64,
        view: LineProfileView,
    },
    RequestFinished {
        generation: u64,
        result: Result<LineProfileResponse, String>,
    },
    NormalizeSet(bool),
    NormalizeToggled,
}

pub(in crate::app) enum MeasurementCommand {
    ObjectsDiscovered {
        layers: Vec<ObjectUiState>,
        tables: Vec<MeasurementUiState>,
        changed: bool,
    },
    ObjectDrawCountsObserved {
        plane: usize,
        counts: HashMap<String, usize>,
    },
    Gate(GateTransition),
    GateDraftCleared,
    GateDraftPointAdded([f64; 2]),
    ObjectContextOpened(ObjectContextMenu),
    ObjectContextClosed,
    Proofread(ProofreadTransition),
    ReviewUndoOffered {
        layer: String,
        object_id: u64,
    },
    ReviewUndoDismissed,
    FeatureLoadStarted,
    FeatureLoadFinished,
    FeatureGenerationChanged,
    ObjectContentChanged,
    ObjectPresentationChanged,
    ObjectMarkerStatsUpdated(Option<(u64, u64)>),
    Profile(ProfileTransition),
    ObjectQueryStarted {
        key: String,
        generation: u64,
    },
    PlaneBoundsObserved {
        plane: Plane,
        bounds: [f64; 6],
    },
    OverlayRequestChanged(Option<(Vec<ObjectOverlayRequest>, u64)>),
    ObjectMarkerCacheUpdated(
        Option<(
            ObjectMarkerCacheKey,
            Arc<newvolim_residency::points::MarkerSet>,
        )>,
    ),
}

macro_rules! measurement_read_accessors {
    ($(($read:ident, $field:ident, $ty:ty)),+ $(,)?) => {$(
        pub(in crate::app) fn $read(self) -> ReadSignal<$ty> { self.$field.read_only() }
    )+};
}

impl MeasurementDomainStore {
    measurement_read_accessors!(
        (
            object_drawn_counts,
            object_drawn_counts,
            [HashMap<String, usize>; 3]
        ),
        (gate_editor, gate_editor, Option<GateEditorState>),
        (gate_polygon_draft, gate_polygon_draft, Vec<[f64; 2]>),
        (
            object_context_menu,
            object_context_menu,
            Option<ObjectContextMenu>
        ),
        (proofread, proofread, ProofreadState),
        (review_undo_toast, review_undo_toast, Option<(String, u64)>),
        (feature_loading, feature_loading, bool),
        (feature_generation, feature_generation, u64),
        (object_content_revision, object_content_revision, u64),
        (
            object_presentation_revision,
            object_presentation_revision,
            u64
        ),
        (object_marker_stats, object_marker_stats, Option<(u64, u64)>),
        (line_profile, line_profile, Option<LineProfileView>),
        (profile_normalize, profile_normalize, bool),
    );
    pub(in crate::app) fn apply(self, command: MeasurementCommand) {
        match command {
            MeasurementCommand::ObjectsDiscovered {
                layers,
                tables,
                changed,
            } => {
                self.object_layers.reconcile_discovery(layers);
                self.measurement_tables.reconcile_discovery(tables);
                if changed {
                    self.object_content_revision
                        .update(|v| *v = v.wrapping_add(1));
                }
            }
            MeasurementCommand::ObjectDrawCountsObserved { plane, counts } => {
                if let Some(target) = self.object_drawn_counts.write().get_mut(plane) {
                    *target = counts;
                }
            }
            MeasurementCommand::Gate(transition) => self.reduce_gate(transition),
            MeasurementCommand::GateDraftCleared => self.gate_polygon_draft.set(Vec::new()),
            MeasurementCommand::GateDraftPointAdded(point) => {
                self.gate_polygon_draft.update(|v| v.push(point))
            }
            MeasurementCommand::ObjectContextOpened(value) => {
                self.object_context_menu.set(Some(value))
            }
            MeasurementCommand::ObjectContextClosed => self.object_context_menu.set(None),
            MeasurementCommand::Proofread(transition) => self.reduce_proofread(transition),
            MeasurementCommand::ReviewUndoOffered { layer, object_id } => {
                self.review_undo_toast.set(Some((layer, object_id)))
            }
            MeasurementCommand::ReviewUndoDismissed => self.review_undo_toast.set(None),
            MeasurementCommand::FeatureLoadStarted => self.feature_loading.set(true),
            MeasurementCommand::FeatureLoadFinished => self.feature_loading.set(false),
            MeasurementCommand::FeatureGenerationChanged => self
                .feature_generation
                .update(|value| *value = value.wrapping_add(1)),
            MeasurementCommand::ObjectContentChanged => self
                .object_content_revision
                .update(|value| *value = value.wrapping_add(1)),
            MeasurementCommand::ObjectPresentationChanged => self
                .object_presentation_revision
                .update(|value| *value = value.wrapping_add(1)),
            MeasurementCommand::ObjectMarkerStatsUpdated(value) => {
                self.object_marker_stats.set(value)
            }
            MeasurementCommand::Profile(transition) => self.reduce_profile(transition),
            MeasurementCommand::ObjectQueryStarted { key, generation } => {
                self.object_query_generations.update_value(|values| {
                    values.insert(key, generation);
                });
            }
            MeasurementCommand::PlaneBoundsObserved { plane, bounds } => self
                .last_plane_object_bounds
                .update_value(|v| *v.get_mut(plane) = Some(bounds)),
            MeasurementCommand::OverlayRequestChanged(value) => {
                self.last_overlay_key.set_value(value)
            }
            MeasurementCommand::ObjectMarkerCacheUpdated(value) => {
                self.object_marker_cache.set_value(value)
            }
        }
    }

    fn reduce_proofread(self, transition: ProofreadTransition) {
        self.proofread.update(|state| match transition {
            ProofreadTransition::ToolSelected(tool) => {
                state.tool = tool;
                state.merge_first = None;
                if tool != Some(ProofTool::Split) {
                    state.split_segment = None;
                    state.seeds_a.clear();
                    state.seeds_b.clear();
                    state.side = SeedSide::A;
                }
            }
            ProofreadTransition::MessageFinished(message) => {
                state.message = Some(message);
                state.busy = false;
            }
            ProofreadTransition::TargetSelected { layer, id, has_map } => {
                state.target_layer = Some(layer);
                state.fragment_count = None;
                state.message = Some(match id {
                    None => "No label at this position".into(),
                    Some(id) if has_map => format!("Selected segment {id}"),
                    Some(id) => format!("Selected label ID {id}"),
                });
            }
            ProofreadTransition::FragmentCountResolved { layer, id, count } => {
                if state.target_layer.as_ref() == Some(&layer) {
                    state.fragment_count = Some((layer, id, count));
                }
            }
            ProofreadTransition::MergeSourceSelected(id) => {
                state.merge_first = Some(id);
                state.message = Some(format!("Merge {id} with: click segment B"));
            }
            ProofreadTransition::MergeSourceCleared => state.merge_first = None,
            ProofreadTransition::SplitSeedAdded {
                segment,
                xyz,
                first,
            } => {
                state.split_segment = Some(segment);
                match state.side {
                    SeedSide::A => state.seeds_a.push(xyz),
                    SeedSide::B => state.seeds_b.push(xyz),
                }
                if first && state.side == SeedSide::A {
                    state.side = SeedSide::B;
                }
                state.message = Some(format!(
                    "Split {segment}: {} A seed(s), {} B seed(s){}",
                    state.seeds_a.len(),
                    state.seeds_b.len(),
                    if state.seeds_a.is_empty() || state.seeds_b.is_empty() {
                        ""
                    } else {
                        " (Enter applies)"
                    }
                ));
            }
            ProofreadTransition::LayerSelected { layer } => {
                state.target_layer = Some(layer);
                state.fragment_count = None;
            }
            ProofreadTransition::SplitReset { message } => {
                state.split_segment = None;
                state.seeds_a.clear();
                state.seeds_b.clear();
                state.side = SeedSide::A;
                state.merge_first = None;
                if message.is_some() {
                    state.message = message;
                }
            }
            ProofreadTransition::OperationStarted(message) => {
                state.busy = true;
                if message.is_some() {
                    state.message = message;
                }
            }
            ProofreadTransition::SideSelected(side) => state.side = side,
            ProofreadTransition::BrushDiameterSet(value) => {
                state.paint_diameter = value.clamp(2.0, 512.0)
            }
            ProofreadTransition::PaintLockSet(value) => state.paint_lock_target = value,
            ProofreadTransition::PaintConflictSet(value) => state.paint_conflict = value,
            ProofreadTransition::SelectionCleared => {
                state.fragment_count = None;
            }
        });
    }

    fn reduce_gate(self, transition: GateTransition) {
        match transition {
            GateTransition::Open(editor) => self.gate_editor.set(Some(editor)),
            GateTransition::Close => {
                if let Some(abort) = self.gate_abort.get_value() {
                    abort.abort();
                }
                self.gate_abort.set_value(None);
                self.gate_editor.set(None);
                self.gate_polygon_draft.set(Vec::new());
            }
            GateTransition::RequestStarted { generation, abort } => {
                if let Some(previous) = self.gate_abort.get_value() {
                    previous.abort();
                }
                self.gate_generation.set_value(generation);
                self.gate_abort.set_value(abort);
                self.gate_editor.update(|e| {
                    if let Some(e) = e {
                        e.loading = true;
                        e.error = None;
                    }
                });
            }
            GateTransition::RequestFinished { generation, result } => {
                if accepts_completion(self.gate_generation.get_value(), generation) {
                    self.gate_abort.set_value(None);
                    self.gate_editor.update(|e| {
                        if let Some(e) = e {
                            e.loading = false;
                            match result {
                                Ok(response) => e.response = Some(response),
                                Err(message) => e.error = Some(message),
                            }
                        }
                    });
                    self.feature_generation.update(|v| *v = v.wrapping_add(1));
                }
            }
            GateTransition::RequestScheduled(generation) => {
                self.gate_generation.set_value(generation);
                self.gate_editor.update(|e| {
                    if let Some(e) = e {
                        e.loading = true;
                        e.error = None;
                    }
                });
            }
            GateTransition::KindSelected(value) => self.gate_editor.update(|editor| {
                if let Some(editor) = editor {
                    let x = editor.plot.x().to_owned();
                    editor.plot = match value {
                        GatePlotKind::Histogram => GatePlotSpec::Histogram { x },
                        GatePlotKind::Scatter => GatePlotSpec::Scatter {
                            x: x.clone(),
                            y: editor.plot.y().unwrap_or(&x).to_owned(),
                            color: editor.plot.color().map(str::to_owned),
                        },
                    };
                }
            }),
            GateTransition::AxisSelected { axis, column } => self.gate_editor.update(|editor| {
                if let Some(editor) = editor {
                    match &mut editor.plot {
                        GatePlotSpec::Histogram { x } if axis == 0 => *x = column,
                        GatePlotSpec::Scatter { x, .. } if axis == 0 => *x = column,
                        GatePlotSpec::Scatter { y, .. } if axis == 1 => *y = column,
                        _ => {}
                    }
                }
            }),
            GateTransition::ColorSelected(value) => self.gate_editor.update(|editor| {
                if let Some(editor) = editor {
                    if let GatePlotSpec::Scatter { color, .. } = &mut editor.plot {
                        *color = value;
                    }
                }
            }),
            GateTransition::LutSelected(value) => self.gate_editor.update(|e| {
                if let Some(e) = e {
                    e.lut = value;
                }
            }),
            GateTransition::FrameAdvanced(t) => self.gate_editor.update(|e| {
                if let Some(e) = e {
                    for clause in &mut e.gate.all {
                        if let GateClause::Frame { frame } = clause {
                            frame.t = t;
                        }
                    }
                }
            }),
            GateTransition::RangeSet {
                endpoint,
                value,
                additive,
            } => self.gate_editor.update(|editor| {
                if let Some(editor) = editor {
                    let fallback = editor
                        .response
                        .as_ref()
                        .map(|r| r.x_range)
                        .unwrap_or([value, value]);
                    let x = editor.plot.x().to_owned();
                    let mut values = editor
                        .gate
                        .all
                        .iter()
                        .find_map(|clause| match clause {
                            GateClause::Range { range } if range.column == x => {
                                Some([range.min, range.max])
                            }
                            _ => None,
                        })
                        .unwrap_or(fallback);
                    if endpoint < values.len() {
                        values[endpoint] = value;
                    }
                    apply_gate_command(
                        &mut editor.gate,
                        GateCommand::RangeSet {
                            column: x,
                            values,
                            additive,
                        },
                    );
                }
            }),
            GateTransition::PolygonSet { vertices, additive } => {
                self.gate_editor.update(|editor| {
                    if let Some(editor) = editor {
                        if let GatePlotSpec::Scatter { x, y, .. } = &editor.plot {
                            apply_gate_command(
                                &mut editor.gate,
                                GateCommand::PolygonSet {
                                    x: x.clone(),
                                    y: y.clone(),
                                    vertices,
                                    additive,
                                },
                            );
                        }
                    }
                })
            }
            GateTransition::ClauseRemoved(index) => self.gate_editor.update(|editor| {
                if let Some(editor) = editor {
                    apply_gate_command(&mut editor.gate, GateCommand::ClauseRemoved(index));
                }
            }),
            GateTransition::FrameScopeSet { current, timepoint } => {
                self.gate_editor.update(|editor| {
                    if let Some(editor) = editor {
                        editor
                            .gate
                            .all
                            .retain(|clause| !matches!(clause, GateClause::Frame { .. }));
                        if current {
                            editor.gate.all.push(GateClause::Frame {
                                frame: FrameGate { t: timepoint },
                            });
                        }
                    }
                })
            }
            GateTransition::TrackGateAdded {
                column,
                stat,
                min,
                max,
            } => self.gate_editor.update(|editor| {
                if let Some(editor) = editor {
                    editor.gate.all.push(GateClause::Track {
                        track: TrackGate {
                            column,
                            stat,
                            min,
                            max,
                        },
                    });
                }
            }),
        }
    }

    fn reduce_profile(self, transition: ProfileTransition) {
        match transition {
            ProfileTransition::Open(view) => self.line_profile.set(Some(view)),
            ProfileTransition::Close => self.line_profile.set(None),
            ProfileTransition::RequestStarted { generation, view } => {
                self.profile_generation.set_value(generation);
                self.line_profile.set(Some(view));
            }
            ProfileTransition::RequestFinished { generation, result } => {
                if self.profile_generation.get_value() == generation {
                    self.line_profile.update(|profile| {
                        if let Some(profile) = profile {
                            profile.loading = false;
                            match result {
                                Ok(response) => profile.response = Some(response),
                                Err(message) => profile.error = Some(message),
                            }
                        }
                    });
                }
            }
            ProfileTransition::NormalizeSet(value) => self.profile_normalize.set(value),
            ProfileTransition::NormalizeToggled => self.profile_normalize.update(|v| *v = !*v),
        }
    }

    pub(in crate::app) fn object_layers(self) -> ObjectLayerStore {
        self.object_layers
    }
    pub(in crate::app) fn measurement_tables(self) -> MeasurementTableStore {
        self.measurement_tables
    }
    pub(in crate::app) fn object_query_generations(self) -> HashMap<String, u64> {
        self.object_query_generations.get_value()
    }
    pub(in crate::app) fn last_plane_object_bounds(self) -> PerPlane<Option<[f64; 6]>> {
        self.last_plane_object_bounds.get_value()
    }
    pub(in crate::app) fn last_overlay_key(self) -> Option<(Vec<ObjectOverlayRequest>, u64)> {
        self.last_overlay_key.get_value()
    }
    pub(in crate::app) fn object_marker_cache(
        self,
    ) -> Option<(
        ObjectMarkerCacheKey,
        Arc<newvolim_residency::points::MarkerSet>,
    )> {
        self.object_marker_cache.get_value()
    }
    pub(in crate::app) fn profile_generation(self) -> u64 {
        self.profile_generation.get_value()
    }
    pub(in crate::app) fn gate_generation(self) -> u64 {
        self.gate_generation.get_value()
    }
    pub fn new() -> Self {
        Self {
            object_layers: ObjectLayerStore::new(),
            measurement_tables: MeasurementTableStore::new(),
            object_drawn_counts: RwSignal::new(std::array::from_fn(|_| HashMap::new())),
            gate_editor: RwSignal::new(None),
            gate_polygon_draft: RwSignal::new(Vec::new()),
            object_context_menu: RwSignal::new(None),
            proofread: RwSignal::new(ProofreadState::default()),
            review_undo_toast: RwSignal::new(None),
            feature_loading: RwSignal::new(false),
            feature_generation: RwSignal::new(0),
            object_content_revision: RwSignal::new(0),
            object_presentation_revision: RwSignal::new(0),
            pending_feature_effects: StoredValue::new(FeatureEffects::default()),
            feature_effect_scheduled: StoredValue::new(false),
            object_query_generations: StoredValue::new(HashMap::new()),
            last_plane_object_bounds: StoredValue::new(PerPlane::from_fn(|_| None)),
            last_overlay_key: StoredValue::new(None),
            object_marker_cache: StoredValue::new(None),
            object_marker_stats: RwSignal::new(None),
            line_profile: RwSignal::new(None),
            profile_normalize: RwSignal::new(false),
            profile_generation: StoredValue::new(0),
            gate_generation: StoredValue::new(0),
            gate_abort: StoredValue::new(None),
        }
    }

    pub fn enqueue_effects(self, effects: FeatureEffects) -> bool {
        self.pending_feature_effects
            .update_value(|pending| *pending = pending.merge(effects));
        if self.feature_effect_scheduled.get_value() {
            false
        } else {
            self.feature_effect_scheduled.set_value(true);
            true
        }
    }

    pub fn take_effects(self) -> FeatureEffects {
        self.feature_effect_scheduled.set_value(false);
        let effects = self.pending_feature_effects.get_value();
        self.pending_feature_effects
            .set_value(FeatureEffects::default());
        effects
    }

    /// Reduce every object presentation command against the keyed presentation authority. The
    /// returned effect set is the sole contract with rendering and persistence.
    pub fn dispatch(self, command: &FeatureCommand) -> FeatureEffects {
        match command {
            FeatureCommand::ToggleMeasurementExpanded { table } => {
                self.measurement_tables.update(|tables| {
                    if let Some(value) =
                        tables.iter_mut().find(|value| value.summary.name == *table)
                    {
                        value.expanded = !value.expanded;
                    }
                });
                return FeatureEffects::default();
            }
            FeatureCommand::DeleteMeasurementTable { table } => {
                self.measurement_tables
                    .update(|tables| tables.retain(|value| value.summary.name != *table));
                return FeatureEffects::BOTH;
            }
            FeatureCommand::SetMeasurementColorBy { table, value } => {
                self.measurement_tables.update(|tables| {
                    if let Some(target) = tables
                        .iter_mut()
                        .find(|target| target.summary.name == *table)
                    {
                        target.color_by = *value;
                        target.filter =
                            value.and_then(|index| target.summary.columns.get(index)?.range);
                    }
                });
                return FeatureEffects::PLANE;
            }
            FeatureCommand::SetMeasurementFilter { table, value } => {
                self.measurement_tables.update(|tables| {
                    if let Some(target) = tables
                        .iter_mut()
                        .find(|target| target.summary.name == *table)
                    {
                        target.filter = Some(*value);
                    }
                });
                return FeatureEffects::PLANE;
            }
            _ => {}
        }
        let (layer, effects) = match command {
            FeatureCommand::ToggleObjectExpanded { layer } => (layer, FeatureEffects::default()),
            FeatureCommand::SetObjectVisible { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetObjectColor { layer, .. }
            | FeatureCommand::SetObjectDisplayMode { layer, .. }
            | FeatureCommand::SetObjectSlab { layer, .. }
            | FeatureCommand::SetObjectColorBy { layer, .. }
            | FeatureCommand::SetObjectFilter { layer, .. } => (layer, FeatureEffects::PLANE),
            FeatureCommand::SetObjectOpacity { layer, .. } => (layer, FeatureEffects::VOLUME),
            FeatureCommand::SetObjectSize { layer, .. }
            | FeatureCommand::SetObjectIsolateSelected3d { layer, .. }
            | FeatureCommand::SetObjectCategorical { layer, .. }
            | FeatureCommand::SetObjectSizeBy { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetObjectPlaneData { layer, .. } => (layer, FeatureEffects::default()),
            FeatureCommand::SetObjectSelection { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::SetObjectReview { layer, .. } => (layer, FeatureEffects::BOTH),
            FeatureCommand::ObjectPresentationChanged { layer, .. } => {
                (layer, FeatureEffects::BOTH)
            }
            _ => return FeatureEffects::default(),
        };
        if matches!(
            command,
            FeatureCommand::SetObjectPlaneData { .. }
                | FeatureCommand::SetObjectSelection { .. }
                | FeatureCommand::SetObjectReview { .. }
        ) {
            self.object_layers
                .update_runtime(layer, |_manifest, target| match command {
                    FeatureCommand::SetObjectPlaneData {
                        plane,
                        points,
                        total,
                        too_dense,
                        decimated,
                        ..
                    } => {
                        *target.plane_points.get_mut(*plane) = points.clone();
                        *target.plane_totals.get_mut(*plane) = *total;
                        *target.plane_too_dense.get_mut(*plane) = *too_dense;
                        *target.plane_decimated.get_mut(*plane) = *decimated;
                    }
                    FeatureCommand::SetObjectSelection { value, .. } => {
                        target.selected = value.clone()
                    }
                    FeatureCommand::SetObjectReview { value, .. } => target.review = value.clone(),
                    _ => unreachable!(),
                });
        } else if let FeatureCommand::SetObjectIsolateSelected3d { value, .. } = command {
            self.object_layers.update_all_presentations(|id, target| {
                target.isolate_selected_3d = *value && id == layer
            });
        } else {
            self.object_layers
                .update_presentation(layer, |target| match command {
                    FeatureCommand::ToggleObjectExpanded { .. } => {
                        target.expanded = !target.expanded
                    }
                    FeatureCommand::SetObjectVisible { value, .. } => {
                        target.visible = *value;
                    }
                    FeatureCommand::SetObjectColor { value, .. } => target.color = *value,
                    FeatureCommand::SetObjectSize { value, .. } => target.size = *value,
                    FeatureCommand::SetObjectOpacity { value, .. } => target.opacity = *value,
                    FeatureCommand::SetObjectDisplayMode { value, .. } => {
                        target.display_mode = *value
                    }
                    FeatureCommand::SetObjectSlab { value, .. } => target.slab = *value,
                    FeatureCommand::SetObjectCategorical { value, .. } => {
                        target.categorical = *value
                    }
                    FeatureCommand::SetObjectColorBy {
                        value, categorical, ..
                    } => {
                        target.color_by = *value;
                        target.categorical = *categorical;
                    }
                    FeatureCommand::SetObjectSizeBy { value, .. } => target.size_by = *value,
                    FeatureCommand::SetObjectFilter { column, value, .. } => {
                        if let Some(filter) = target.filters.get_mut(*column) {
                            *filter = Some(*value);
                        }
                    }
                    FeatureCommand::ObjectPresentationChanged { value, .. } => {
                        *target = value.clone()
                    }
                    FeatureCommand::SetObjectIsolateSelected3d { .. } => unreachable!(),
                    _ => unreachable!("label command was filtered before object reduction"),
                });
            if matches!(
                command,
                FeatureCommand::SetObjectVisible { value: false, .. }
            ) {
                self.object_layers
                    .update_runtime(layer, |_manifest, target| {
                        target.plane_points = PerPlane::from_fn(|_| Vec::new());
                        target.plane_totals = PerPlane::from_fn(|_| 0);
                        target.plane_too_dense = PerPlane::from_fn(|_| false);
                        target.plane_decimated = PerPlane::from_fn(|_| false);
                    });
            }
        }
        if matches!(
            command,
            FeatureCommand::ToggleObjectExpanded { .. } | FeatureCommand::SetObjectPlaneData { .. }
        ) {
            effects
        } else {
            effects.object()
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn measurement_boundary_accepts_only_named_transitions() {
        let source = include_str!("measurement_store.rs");
        assert!(!source.contains(concat!("Box<dyn ", "FnOnce")));
        assert!(!source.contains(concat!("Edit", "Proofread")));
        assert!(!source.contains(concat!("EditGate", "Editor")));
        assert!(!source.contains(concat!("EditLine", "Profile")));
        assert!(!source.contains(concat!("EditObjectQuery", "Generations")));
        assert!(source.contains("fn reduce_proofread"));
        assert!(source.contains("fn reduce_gate"));
        assert!(source.contains("fn reduce_profile"));
    }
}
