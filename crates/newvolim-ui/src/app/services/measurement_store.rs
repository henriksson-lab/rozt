//! Measurement, gating and object-review domain service.

use crate::app::features::labels::proofread::{ProofTool, ProofreadState, SeedSide};
use crate::app::features::measurements::object_ui_state::{
    ObjectContextMenu, ObjectManifestSnapshot, ObjectPresentation, ObjectRuntime, ObjectUiState,
};
use crate::app::features::measurements::ui_state::MeasurementUiState;
use crate::app::services::feature_store::{
    FeatureEffects, LayerId, MeasurementPresentationCommand, ObjectCommand,
};
use crate::dataset_workspace::DatasetTabId;
use crate::measurement_gate::{accepts_completion, apply_gate_command, GateCommand};
use crate::measurement_gate::{GateEditorState, GatePlotSpec, MeasurementLut};
use leptos::prelude::*;
use newvolim_protocol::OrthogonalPlane as Plane;
use newvolim_protocol::{
    FrameGate, GateClause, GateDefinition, GatePlotKind, GatePlotResponse, GeneGroup,
    LabelPaintConflictPolicy, LineProfile as LineProfileResponse, ObjectOverlayRequest, PerPlane,
    PolygonGate, RangeGate, SavedGateClause, SavedGateDefinition, SelectedLabel3dRequest,
    TrackGate, TrackStat,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub(in crate::app) fn encode_gate(gate: &GateDefinition) -> SavedGateDefinition {
    SavedGateDefinition {
        all: gate
            .all
            .iter()
            .filter_map(|clause| {
                Some(match clause {
                    GateClause::Categories { .. } => return None,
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
            })
            .collect(),
    }
}

pub(in crate::app) fn decode_gate(gate: SavedGateDefinition) -> GateDefinition {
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

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct LineProfileView {
    pub(in crate::app) plane: newvolim_protocol::OrthogonalPlane,
    pub(in crate::app) line: [[f64; 2]; 2],
    pub(in crate::app) level: u32,
    pub(in crate::app) response: Option<newvolim_protocol::LineProfile>,
    pub(in crate::app) loading: bool,
    pub(in crate::app) error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct ObjectMarkerCacheKey {
    pub tab: DatasetTabId,
    pub overlays: Vec<ObjectOverlayRequest>,
    pub selected_labels: Vec<SelectedLabel3dRequest>,
    pub budget: u32,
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
    pub fn gene_groups(self, layer: &LayerId) -> Vec<GeneGroup> {
        self.0.with(|state| {
            state
                .manifests
                .get(layer)
                .map(|manifest| manifest.summary.gene_groups.clone())
                .unwrap_or_default()
        })
    }
    pub fn hidden_gene_groups(self, layer: &LayerId) -> BTreeSet<u64> {
        self.0.with(|state| {
            state
                .presentations
                .get(layer)
                .map(|presentation| presentation.hidden_gene_groups.clone())
                .unwrap_or_default()
        })
    }
    pub fn gene_colors_active(self, layer: &LayerId) -> bool {
        self.0
            .with(|state| {
                let presentation = state.presentations.get(layer)?;
                let manifest = state.manifests.get(layer)?;
                let column = manifest.summary.columns.get(presentation.color_by?)?;
                Some(presentation.categorical && column.name == "gene_id")
            })
            .unwrap_or(false)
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
struct FeatureEffectQueue {
    pending: StoredValue<FeatureEffects>,
    scheduled: StoredValue<bool>,
}

impl FeatureEffectQueue {
    fn new() -> Self {
        Self {
            pending: StoredValue::new(FeatureEffects::default()),
            scheduled: StoredValue::new(false),
        }
    }

    fn enqueue(self, effects: FeatureEffects) -> bool {
        self.pending
            .update_value(|pending| *pending = pending.merge(effects));
        if self.scheduled.get_value() {
            false
        } else {
            self.scheduled.set_value(true);
            true
        }
    }

    fn take(self) -> FeatureEffects {
        self.scheduled.set_value(false);
        let effects = self.pending.get_value();
        self.pending.set_value(FeatureEffects::default());
        effects
    }
}

#[derive(Clone, Copy)]
struct MeasurementTables {
    object_layers: ObjectLayerStore,
    measurement_tables: MeasurementTableStore,
}

impl MeasurementTables {
    fn new() -> Self {
        Self {
            object_layers: ObjectLayerStore::new(),
            measurement_tables: MeasurementTableStore::new(),
        }
    }

    fn reconcile(self, layers: Vec<ObjectUiState>, tables: Vec<MeasurementUiState>) {
        self.object_layers.reconcile_discovery(layers);
        self.measurement_tables.reconcile_discovery(tables);
    }
}

#[derive(Clone, Copy)]
struct LineProfileState {
    profile: RwSignal<Option<LineProfileView>>,
    normalize: RwSignal<bool>,
    generation: StoredValue<u64>,
}

impl LineProfileState {
    fn new() -> Self {
        Self {
            profile: RwSignal::new(None),
            normalize: RwSignal::new(false),
            generation: StoredValue::new(0),
        }
    }

    fn reduce(self, transition: ProfileTransition) {
        match transition {
            ProfileTransition::Open(view) => self.profile.set(Some(view)),
            ProfileTransition::Close => self.profile.set(None),
            ProfileTransition::RequestStarted { generation, view } => {
                self.generation.set_value(generation);
                self.profile.set(Some(view));
            }
            ProfileTransition::RequestFinished { generation, result } => {
                if self.generation.get_value() == generation {
                    self.profile.update(|profile| {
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
            ProfileTransition::NormalizeSet(value) => self.normalize.set(value),
            ProfileTransition::NormalizeToggled => self.normalize.update(|value| *value = !*value),
        }
    }
}

#[derive(Clone, Copy)]
struct GateRequestState {
    editor: RwSignal<Option<GateEditorState>>,
    polygon_draft: RwSignal<Vec<[f64; 2]>>,
    generation: StoredValue<u64>,
    abort: StoredValue<Option<web_sys::AbortController>>,
}

impl GateRequestState {
    fn new() -> Self {
        Self {
            editor: RwSignal::new(None),
            polygon_draft: RwSignal::new(Vec::new()),
            generation: StoredValue::new(0),
            abort: StoredValue::new(None),
        }
    }
}

#[derive(Clone, Copy)]
struct ObjectPresentationCache {
    drawn_counts: RwSignal<[HashMap<String, usize>; 3]>,
    context_menu: RwSignal<Option<ObjectContextMenu>>,
    review_undo_toast: RwSignal<Option<(String, u64)>>,
    content_revision: RwSignal<u64>,
    presentation_revision: RwSignal<u64>,
    query_generations: StoredValue<HashMap<String, u64>>,
    last_plane_bounds: StoredValue<PerPlane<Option<[f64; 6]>>>,
    last_overlay_key: StoredValue<Option<(Vec<ObjectOverlayRequest>, u64)>>,
    marker_cache: StoredValue<
        Option<(
            ObjectMarkerCacheKey,
            Arc<newvolim_residency::points::MarkerSet>,
        )>,
    >,
    marker_stats: RwSignal<Option<(u64, u64)>>,
}

impl ObjectPresentationCache {
    fn new() -> Self {
        Self {
            drawn_counts: RwSignal::new(std::array::from_fn(|_| HashMap::new())),
            context_menu: RwSignal::new(None),
            review_undo_toast: RwSignal::new(None),
            content_revision: RwSignal::new(0),
            presentation_revision: RwSignal::new(0),
            query_generations: StoredValue::new(HashMap::new()),
            last_plane_bounds: StoredValue::new(PerPlane::from_fn(|_| None)),
            last_overlay_key: StoredValue::new(None),
            marker_cache: StoredValue::new(None),
            marker_stats: RwSignal::new(None),
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::app) struct MeasurementDomainStore {
    tables: MeasurementTables,
    gates: GateRequestState,
    presentation: ObjectPresentationCache,
    profile: LineProfileState,
    effects: FeatureEffectQueue,
    proofread: RwSignal<ProofreadState>,
    feature_loading: RwSignal<bool>,
    feature_generation: RwSignal<u64>,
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
    SurfacePaintModeSet(crate::app::features::labels::proofread::SurfacePaintMode),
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
        (proofread, proofread, ProofreadState),
        (feature_loading, feature_loading, bool),
        (feature_generation, feature_generation, u64),
    );
    pub(in crate::app) fn object_drawn_counts(self) -> ReadSignal<[HashMap<String, usize>; 3]> {
        self.presentation.drawn_counts.read_only()
    }
    pub(in crate::app) fn gate_editor(self) -> ReadSignal<Option<GateEditorState>> {
        self.gates.editor.read_only()
    }
    pub(in crate::app) fn gate_polygon_draft(self) -> ReadSignal<Vec<[f64; 2]>> {
        self.gates.polygon_draft.read_only()
    }
    pub(in crate::app) fn object_context_menu(self) -> ReadSignal<Option<ObjectContextMenu>> {
        self.presentation.context_menu.read_only()
    }
    pub(in crate::app) fn review_undo_toast(self) -> ReadSignal<Option<(String, u64)>> {
        self.presentation.review_undo_toast.read_only()
    }
    pub(in crate::app) fn object_content_revision(self) -> ReadSignal<u64> {
        self.presentation.content_revision.read_only()
    }
    pub(in crate::app) fn object_presentation_revision(self) -> ReadSignal<u64> {
        self.presentation.presentation_revision.read_only()
    }
    pub(in crate::app) fn object_marker_stats(self) -> ReadSignal<Option<(u64, u64)>> {
        self.presentation.marker_stats.read_only()
    }
    pub(in crate::app) fn line_profile(self) -> ReadSignal<Option<LineProfileView>> {
        self.profile.profile.read_only()
    }
    pub(in crate::app) fn profile_normalize(self) -> ReadSignal<bool> {
        self.profile.normalize.read_only()
    }
    pub(in crate::app) fn apply(self, command: MeasurementCommand) {
        match command {
            MeasurementCommand::ObjectsDiscovered {
                layers,
                tables,
                changed,
            } => {
                self.tables.reconcile(layers, tables);
                if changed {
                    self.presentation
                        .content_revision
                        .update(|v| *v = v.wrapping_add(1));
                }
            }
            MeasurementCommand::ObjectDrawCountsObserved { plane, counts } => {
                if let Some(target) = self.presentation.drawn_counts.write().get_mut(plane) {
                    *target = counts;
                }
            }
            MeasurementCommand::Gate(transition) => {
                self.gates.reduce(transition, self.feature_generation)
            }
            MeasurementCommand::GateDraftCleared => self.gates.polygon_draft.set(Vec::new()),
            MeasurementCommand::GateDraftPointAdded(point) => {
                self.gates.polygon_draft.update(|v| v.push(point))
            }
            MeasurementCommand::ObjectContextOpened(value) => {
                self.presentation.context_menu.set(Some(value))
            }
            MeasurementCommand::ObjectContextClosed => self.presentation.context_menu.set(None),
            MeasurementCommand::Proofread(transition) => self.reduce_proofread(transition),
            MeasurementCommand::ReviewUndoOffered { layer, object_id } => self
                .presentation
                .review_undo_toast
                .set(Some((layer, object_id))),
            MeasurementCommand::ReviewUndoDismissed => {
                self.presentation.review_undo_toast.set(None)
            }
            MeasurementCommand::FeatureLoadStarted => self.feature_loading.set(true),
            MeasurementCommand::FeatureLoadFinished => self.feature_loading.set(false),
            MeasurementCommand::FeatureGenerationChanged => self
                .feature_generation
                .update(|value| *value = value.wrapping_add(1)),
            MeasurementCommand::ObjectContentChanged => self
                .presentation
                .content_revision
                .update(|value| *value = value.wrapping_add(1)),
            MeasurementCommand::ObjectPresentationChanged => self
                .presentation
                .presentation_revision
                .update(|value| *value = value.wrapping_add(1)),
            MeasurementCommand::ObjectMarkerStatsUpdated(value) => {
                self.presentation.marker_stats.set(value)
            }
            MeasurementCommand::Profile(transition) => self.profile.reduce(transition),
            MeasurementCommand::ObjectQueryStarted { key, generation } => {
                self.presentation.query_generations.update_value(|values| {
                    values.insert(key, generation);
                });
            }
            MeasurementCommand::PlaneBoundsObserved { plane, bounds } => self
                .presentation
                .last_plane_bounds
                .update_value(|v| *v.get_mut(plane) = Some(bounds)),
            MeasurementCommand::OverlayRequestChanged(value) => {
                self.presentation.last_overlay_key.set_value(value)
            }
            MeasurementCommand::ObjectMarkerCacheUpdated(value) => {
                self.presentation.marker_cache.set_value(value)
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
            ProofreadTransition::SurfacePaintModeSet(value) => state.surface_paint_mode = value,
            ProofreadTransition::PaintConflictSet(value) => state.paint_conflict = value,
            ProofreadTransition::SelectionCleared => {
                state.fragment_count = None;
            }
        });
    }
}

impl GateRequestState {
    fn reduce(self, transition: GateTransition, feature_generation: RwSignal<u64>) {
        match transition {
            GateTransition::Open(editor) => self.editor.set(Some(editor)),
            GateTransition::Close => {
                if let Some(abort) = self.abort.get_value() {
                    abort.abort();
                }
                self.abort.set_value(None);
                self.editor.set(None);
                self.polygon_draft.set(Vec::new());
            }
            GateTransition::RequestStarted { generation, abort } => {
                if let Some(previous) = self.abort.get_value() {
                    previous.abort();
                }
                self.generation.set_value(generation);
                self.abort.set_value(abort);
                self.editor.update(|e| {
                    if let Some(e) = e {
                        e.loading = true;
                        e.error = None;
                    }
                });
            }
            GateTransition::RequestFinished { generation, result } => {
                if accepts_completion(self.generation.get_value(), generation) {
                    self.abort.set_value(None);
                    self.editor.update(|e| {
                        if let Some(e) = e {
                            e.loading = false;
                            match result {
                                Ok(response) => e.response = Some(response),
                                Err(message) => e.error = Some(message),
                            }
                        }
                    });
                    feature_generation.update(|v| *v = v.wrapping_add(1));
                }
            }
            GateTransition::RequestScheduled(generation) => {
                self.generation.set_value(generation);
                self.editor.update(|e| {
                    if let Some(e) = e {
                        e.loading = true;
                        e.error = None;
                    }
                });
            }
            GateTransition::KindSelected(value) => self.editor.update(|editor| {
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
            GateTransition::AxisSelected { axis, column } => self.editor.update(|editor| {
                if let Some(editor) = editor {
                    match &mut editor.plot {
                        GatePlotSpec::Histogram { x } if axis == 0 => *x = column,
                        GatePlotSpec::Scatter { x, .. } if axis == 0 => *x = column,
                        GatePlotSpec::Scatter { y, .. } if axis == 1 => *y = column,
                        _ => {}
                    }
                }
            }),
            GateTransition::ColorSelected(value) => self.editor.update(|editor| {
                if let Some(editor) = editor {
                    if let GatePlotSpec::Scatter { color, .. } = &mut editor.plot {
                        *color = value;
                    }
                }
            }),
            GateTransition::LutSelected(value) => self.editor.update(|e| {
                if let Some(e) = e {
                    e.lut = value;
                }
            }),
            GateTransition::FrameAdvanced(t) => self.editor.update(|e| {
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
            } => self.editor.update(|editor| {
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
            GateTransition::PolygonSet { vertices, additive } => self.editor.update(|editor| {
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
            }),
            GateTransition::ClauseRemoved(index) => self.editor.update(|editor| {
                if let Some(editor) = editor {
                    apply_gate_command(&mut editor.gate, GateCommand::ClauseRemoved(index));
                }
            }),
            GateTransition::FrameScopeSet { current, timepoint } => self.editor.update(|editor| {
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
            }),
            GateTransition::TrackGateAdded {
                column,
                stat,
                min,
                max,
            } => self.editor.update(|editor| {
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
}

impl MeasurementDomainStore {
    pub(in crate::app) fn object_layers(self) -> ObjectLayerStore {
        self.tables.object_layers
    }
    pub(in crate::app) fn measurement_tables(self) -> MeasurementTableStore {
        self.tables.measurement_tables
    }
    pub(in crate::app) fn object_query_generations(self) -> HashMap<String, u64> {
        self.presentation.query_generations.get_value()
    }
    pub(in crate::app) fn last_plane_object_bounds(self) -> PerPlane<Option<[f64; 6]>> {
        self.presentation.last_plane_bounds.get_value()
    }
    pub(in crate::app) fn last_overlay_key(self) -> Option<(Vec<ObjectOverlayRequest>, u64)> {
        self.presentation.last_overlay_key.get_value()
    }
    pub(in crate::app) fn object_marker_cache(
        self,
    ) -> Option<(
        ObjectMarkerCacheKey,
        Arc<newvolim_residency::points::MarkerSet>,
    )> {
        self.presentation.marker_cache.get_value()
    }
    pub(in crate::app) fn profile_generation(self) -> u64 {
        self.profile.generation.get_value()
    }
    pub(in crate::app) fn gate_generation(self) -> u64 {
        self.gates.generation.get_value()
    }
    pub fn new() -> Self {
        Self {
            tables: MeasurementTables::new(),
            gates: GateRequestState::new(),
            presentation: ObjectPresentationCache::new(),
            profile: LineProfileState::new(),
            effects: FeatureEffectQueue::new(),
            proofread: RwSignal::new(ProofreadState::default()),
            feature_loading: RwSignal::new(false),
            feature_generation: RwSignal::new(0),
        }
    }

    pub fn enqueue_effects(self, effects: FeatureEffects) -> bool {
        self.effects.enqueue(effects)
    }

    pub fn take_effects(self) -> FeatureEffects {
        self.effects.take()
    }

    pub fn dispatch_measurement(self, command: &MeasurementPresentationCommand) -> FeatureEffects {
        use MeasurementPresentationCommand::*;
        match command {
            ToggleExpanded { table } => {
                self.tables.measurement_tables.update(|tables| {
                    if let Some(value) =
                        tables.iter_mut().find(|value| value.summary.name == *table)
                    {
                        value.expanded = !value.expanded;
                    }
                });
                FeatureEffects::default()
            }
            Delete { table } => {
                self.tables
                    .measurement_tables
                    .update(|tables| tables.retain(|value| value.summary.name != *table));
                FeatureEffects::BOTH
            }
            SetColorBy { table, value } => {
                self.tables.measurement_tables.update(|tables| {
                    if let Some(target) = tables
                        .iter_mut()
                        .find(|target| target.summary.name == *table)
                    {
                        target.color_by = *value;
                        target.filter =
                            value.and_then(|index| target.summary.columns.get(index)?.range);
                    }
                });
                FeatureEffects::PLANE
            }
            SetFilter { table, value } => {
                self.tables.measurement_tables.update(|tables| {
                    if let Some(target) = tables
                        .iter_mut()
                        .find(|target| target.summary.name == *table)
                    {
                        target.filter = Some(*value);
                    }
                });
                FeatureEffects::PLANE
            }
        }
    }

    /// Reduce object commands against the keyed object authority. An object command cannot
    /// mutate label, tracking, vessel, or measurement-table state by construction.
    pub fn dispatch_object(self, command: &ObjectCommand) -> FeatureEffects {
        use ObjectCommand::*;
        let (layer, effects) = match command {
            ToggleExpanded { layer } => (layer, FeatureEffects::default()),
            SetVisible { layer, .. }
            | SetMarkerFilter { layer, .. }
            | SetGeneGroupVisible { layer, .. }
            | ShowAllGeneGroups { layer } => (layer, FeatureEffects::BOTH),
            SetColor { layer, .. }
            | SetDisplayMode { layer, .. }
            | SetSlab { layer, .. }
            | SetShapeBy { layer, .. }
            | SetFilter { layer, .. } => (layer, FeatureEffects::PLANE),
            SetOpacity { layer, .. } => (layer, FeatureEffects::VOLUME),
            SetSize { layer, .. }
            | SetIsolateSelected3d { layer, .. }
            | SetColorBy { layer, .. }
            | SetCategorical { layer, .. }
            | SetSizeBy { layer, .. } => (layer, FeatureEffects::BOTH),
            SetPlaneData { layer, .. } => (layer, FeatureEffects::default()),
            SetSelection { layer, .. } | SetReview { layer, .. } => (layer, FeatureEffects::BOTH),
            PresentationChanged { layer, .. } => (layer, FeatureEffects::BOTH),
        };
        if matches!(
            command,
            SetPlaneData { .. } | SetSelection { .. } | SetReview { .. }
        ) {
            self.tables
                .object_layers
                .update_runtime(layer, |_manifest, target| match command {
                    SetPlaneData {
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
                    SetSelection { value, .. } => target.selected = value.clone(),
                    SetReview { value, .. } => target.review = value.clone(),
                    _ => unreachable!(),
                });
        } else if let SetIsolateSelected3d { value, .. } = command {
            self.tables
                .object_layers
                .update_all_presentations(|id, target| {
                    target.isolate_selected_3d = *value && id == layer
                });
        } else {
            self.tables
                .object_layers
                .update_presentation(layer, |target| match command {
                    ToggleExpanded { .. } => target.expanded = !target.expanded,
                    SetVisible { value, .. } => {
                        target.visible = *value;
                    }
                    SetColor { value, .. } => target.color = *value,
                    SetSize { value, .. } => target.size = *value,
                    SetOpacity { value, .. } => target.opacity = *value,
                    SetDisplayMode { value, .. } => target.display_mode = *value,
                    SetSlab { value, .. } => target.slab = *value,
                    SetCategorical { value, .. } => target.categorical = *value,
                    SetColorBy {
                        value, categorical, ..
                    } => {
                        target.color_by = *value;
                        target.categorical = *categorical;
                    }
                    SetSizeBy { value, .. } => target.size_by = *value,
                    SetShapeBy { value, .. } => target.shape_by = *value,
                    SetMarkerFilter { value, .. } => target.marker_filter = value.clone(),
                    SetGeneGroupVisible { group, value, .. } => {
                        if *value {
                            target.hidden_gene_groups.remove(group);
                        } else {
                            target.hidden_gene_groups.insert(*group);
                        }
                    }
                    ShowAllGeneGroups { .. } => target.hidden_gene_groups.clear(),
                    SetFilter { column, value, .. } => {
                        if let Some(filter) = target.filters.get_mut(*column) {
                            *filter = Some(*value);
                        }
                    }
                    PresentationChanged { value, .. } => *target = value.clone(),
                    SetIsolateSelected3d { .. } => unreachable!(),
                    SetPlaneData { .. } | SetSelection { .. } | SetReview { .. } => unreachable!(),
                });
            if matches!(command, SetVisible { value: false, .. }) {
                self.tables
                    .object_layers
                    .update_runtime(layer, |_manifest, target| {
                        target.plane_points = PerPlane::from_fn(|_| Vec::new());
                        target.plane_totals = PerPlane::from_fn(|_| 0);
                        target.plane_too_dense = PerPlane::from_fn(|_| false);
                        target.plane_decimated = PerPlane::from_fn(|_| false);
                    });
            }
        }
        if matches!(command, ToggleExpanded { .. } | SetPlaneData { .. }) {
            effects
        } else {
            effects.object_presentation()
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
        assert!(source.contains("impl GateRequestState"));
        assert!(source.contains("impl LineProfileState"));
        assert!(source.contains("struct FeatureEffectQueue"));
        assert!(source.contains("struct MeasurementTables"));
        assert!(source.contains("struct ObjectPresentationCache"));
    }
}
