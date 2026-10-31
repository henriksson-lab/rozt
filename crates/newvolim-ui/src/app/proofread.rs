//! Proofreading of a label layer's fragment -> segment map: the Proofread ribbon tab, its
//! tools (select, merge, split, detach), undo/redo, "show fragments", and the label context
//! menu's proofreading commands. Every edit is sent with the map revision this client last
//! saw; a 409 (another edit got there first) refreshes the status and says so.

use super::feature_store::LayerId;
use super::http_client::{get_route, post_route};
use super::{
    spawn_local, AnnotationCommand, AnnotationTool, FeatureCommand, LabelUiState, Plane, Session,
};
use crate::api;
use crate::api::{
    route_target, segment_map_url, LabelInspection, LabelPaintConflictPolicy, LabelPaintRequest,
    LabelPaintTarget, LabelSummary, SegmentDetachRequest, SegmentMergeRequest, SegmentSplitRequest,
    SegmentUndoRequest,
};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;

fn typed_display_entity(
    summary: &LabelSummary,
    local_id: u64,
    timepoint: u32,
) -> Option<ngff_label_map::EntityKey> {
    let graph = summary.identity_graph.as_ref()?;
    let description = graph.domains.get(&graph.default_display_domain)?;
    Some(ngff_label_map::EntityKey {
        domain: graph.default_display_domain.clone(),
        id: match description.scope {
            ngff_label_map::IdScope::Dataset => ngff_label_map::ScopedId::dataset(local_id),
            ngff_label_map::IdScope::Timepoint => {
                ngff_label_map::ScopedId::at_time(timepoint, local_id)
            }
        },
    })
}

/// The active proofreading tool. Clicks go to it while the annotation tool is Select.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProofTool {
    Select,
    /// Sample a segment on pointer-down and paint that frozen identity for the whole drag.
    Paint,
    /// Click segment A, then segment B.
    Merge,
    /// Place seed points of part A and part B inside one segment, then Apply.
    Split,
    /// Click a fragment to move it into a new segment.
    Detach,
}

impl ProofTool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Paint => "Paint",
            Self::Merge => "Merge",
            Self::Split => "Split",
            Self::Detach => "Detach",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Select => "Select a segment (V)",
            Self::Paint => {
                "Pick an object and paint its identity; start on background to erase (B)"
            }
            Self::Merge => "Merge: click segment A, then segment B (M)",
            Self::Split => {
                "Split: click seeds of part A and part B inside one segment, then Apply or Enter; Esc cancels"
            }
            Self::Detach => "Detach: click a fragment to move it into a new segment",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Select => "v",
            Self::Paint => "b",
            Self::Merge => "m",
            Self::Split => "s",
            Self::Detach => "d",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeedSide {
    #[default]
    A,
    B,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProofreadState {
    /// The label layer being inspected or edited; `None` picks a visible layer, then the first.
    pub layer: Option<String>,
    pub tool: Option<ProofTool>,
    pub merge_first: Option<u64>,
    /// The segment the split seeds lie in (set by the first seed).
    pub split_segment: Option<u64>,
    /// Seeds as level-0 voxels `[x, y, z]`.
    pub seeds_a: Vec<[u32; 3]>,
    pub seeds_b: Vec<[u32; 3]>,
    pub side: SeedSide,
    pub selected: Option<u64>,
    pub selected_fragments: Option<usize>,
    /// The last result or error, shown in the ribbon.
    pub message: Option<String>,
    pub busy: bool,
    /// Brush diameter in CSS pixels. The pane converts it to level-zero voxels per stroke.
    pub paint_diameter: f64,
    /// Continue painting the selected object even when a stroke starts on background.
    pub paint_lock_target: bool,
    pub paint_conflict: LabelPaintConflictPolicy,
}

impl Default for ProofreadState {
    fn default() -> Self {
        Self {
            layer: None,
            tool: None,
            merge_first: None,
            split_segment: None,
            seeds_a: Vec::new(),
            seeds_b: Vec::new(),
            side: SeedSide::A,
            selected: None,
            selected_fragments: None,
            message: None,
            busy: false,
            paint_diameter: 24.0,
            paint_lock_target: false,
            paint_conflict: LabelPaintConflictPolicy::Overwrite,
        }
    }
}

/// Proofreading commands carried by the label context menu.
#[derive(Clone, Debug, PartialEq)]
pub struct ProofContext {
    pub layer: String,
    pub segment: u64,
    pub xyz: [u32; 3],
}

fn conflict_message(action: &str, message: &str) -> String {
    if message.contains(" 409 ") || message.contains("revision conflict") {
        format!("{action}: the map was edited elsewhere; refreshed, try again")
    } else {
        format!("{action} failed: {message}")
    }
}

impl Session {
    /// The label layer the Proofread tab acts on.
    pub(super) fn proof_layer(self) -> Option<LabelUiState> {
        let wanted = self
            .measurement_store()
            .proofread()
            .with_untracked(|state| state.layer.clone());
        Self::pick_proof_layer(
            &self.feature_store().label_layers().get_untracked(),
            wanted.as_deref(),
        )
    }

    pub(super) fn pick_proof_layer(
        layers: &[LabelUiState],
        wanted: Option<&str>,
    ) -> Option<LabelUiState> {
        wanted
            .and_then(|name| layers.iter().find(|layer| layer.summary.name == name))
            .or_else(|| layers.iter().find(|layer| layer.visible))
            .or_else(|| layers.first())
            .cloned()
    }

    /// Whether "show fragments" applies to tiles of label `name`.
    pub(super) fn shows_fragments(self, name: &str) -> bool {
        self.feature_store().label_layers().with(|layers| {
            layers
                .iter()
                .find(|layer| layer.summary.name == name)
                .is_some_and(|layer| layer.show_fragments)
        })
    }

    pub(super) fn set_proof_tool(self, tool: Option<ProofTool>) {
        if tool.is_some() {
            self.annotation_store()
                .dispatch(AnnotationCommand::SelectTool(AnnotationTool::Select));
            self.annotation_store()
                .dispatch(AnnotationCommand::ClearDraft);
        }
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::ToolSelected(tool),
            ));
    }

    fn proof_message(self, message: impl Into<String>) {
        let message = message.into();
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::MessageFinished(message),
            ));
    }

    fn proof_failed(self, name: &str, action: &str, message: String) {
        let text = conflict_message(action, &message);
        self.proof_message(text.clone());
        self.fail(text);
        let _ = name;
        self.refresh_segment_maps(false);
    }

    fn proof_revision(self, name: &str) -> u64 {
        self.feature_store()
            .label_layers()
            .get_untracked()
            .iter()
            .find(|layer| layer.summary.name == name)
            .and_then(|layer| layer.segment_map.as_ref().map(|m| m.revision))
            .unwrap_or(0)
    }

    fn proof_url(self, name: &str, suffix: &str) -> Option<String> {
        let dataset = self.dataset.get_untracked()?;
        Some(format!(
            "{}{suffix}",
            segment_map_url(&self.origin.get_untracked(), &dataset, name)
        ))
    }

    /// Select mask `id`; mapped layers also fetch the segment's fragment count.
    pub(super) fn select_proof_segment(self, name: String, id: u64) {
        let has_map = self
            .feature_store()
            .label_layers()
            .get_untracked()
            .iter()
            .any(|layer| {
                layer.summary.name == name
                    && (layer.summary.has_segment_map
                        || layer.segment_map.as_ref().is_some_and(|map| map.present))
            });
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::TargetSelected {
                    layer: name.clone(),
                    id: (id != 0).then_some(id),
                    has_map,
                },
            ));
        if id == 0 {
            self.dispatch_feature(FeatureCommand::ClearLabelSelection {
                layer: LayerId::new(name.clone()),
            });
        } else if let Some(layer) = self
            .feature_store()
            .label_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
        {
            if layer
                .selected
                .as_ref()
                .is_none_or(|selected| selected.id != id)
            {
                self.dispatch_feature(FeatureCommand::SelectLabel {
                    layer: layer.id().clone(),
                    additive: false,
                    value: LabelInspection {
                        id,
                        name: None,
                        acronym: None,
                        fragment: None,
                        segment_map_revision: None,
                        stored_entity: None,
                        display_entity: typed_display_entity(
                            &layer.summary,
                            id,
                            self.workspace_store().timepoint.get_untracked(),
                        ),
                        related_entities: Default::default(),
                    },
                });
            }
        }
        if id == 0 {
            self.status.set("No label at this position".into());
            return;
        }
        self.status.set(if has_map {
            format!("Selected {name} · segment {id}")
        } else {
            format!("Selected {name} · ID {id}")
        });
        if !has_map {
            return;
        }
        let target = match api::route_target::<newvolim_api_contracts::endpoints::SegmentInfoRoute>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelSegmentPath {
                dataset: self.dataset.get_untracked().unwrap_or_default(),
                label: name.clone(),
                segment: id,
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proof_message(message),
        };
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let Some(layer_id) = self
            .feature_store()
            .label_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
            .map(|layer| layer.id().clone())
        else {
            return;
        };
        let content_revision = self
            .feature_store()
            .label_content_revision()
            .get_untracked();
        spawn_local(async move {
            match get_route(&target).await {
                Ok(info)
                    if self.accepts_workspace_request(&identity)
                        && self
                            .feature_store()
                            .label_content_revision()
                            .get_untracked()
                            == content_revision
                        && self
                            .feature_store()
                            .label_layers()
                            .get_untracked()
                            .iter()
                            .any(|layer| layer.id() == &layer_id) =>
                {
                    self.measurement_store()
                        .apply(super::MeasurementCommand::Proofread(
                            super::ProofreadTransition::FragmentCountResolved {
                                layer: name,
                                id: info.segment,
                                count: info.fragment_count,
                            },
                        ))
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.proof_message(format!("Fragment count unavailable: {message}"))
                }
                Err(_) => {}
            }
        });
    }

    /// Reflect the latest member of a multi-selection in the Mask ribbon without replacing the
    /// retained label selection set.
    pub(super) fn sync_proof_selection_target(self, name: &str, id: Option<u64>) {
        let has_map = self
            .feature_store()
            .label_layers()
            .get_untracked()
            .iter()
            .any(|layer| {
                layer.summary.name == name
                    && (layer.summary.has_segment_map
                        || layer.segment_map.as_ref().is_some_and(|map| map.present))
            });
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::TargetSelected {
                    layer: name.to_owned(),
                    id,
                    has_map,
                },
            ));
        self.status.set(match id {
            None => "No label selected".into(),
            Some(id) if has_map => format!("Selected {name} · segment {id}"),
            Some(id) => format!("Selected {name} · ID {id}"),
        });
    }

    /// Show only segment `id` of label `name`.
    pub(super) fn isolate_proof_segment(self, name: String, id: u64) {
        self.select_proof_segment(name.clone(), id);
        self.dispatch_feature(FeatureCommand::SetIsolate {
            layer: LayerId::new(name),
            value: true,
        });
    }

    /// A click on the proofread layer while a proofreading tool is active. Returns whether the
    /// click was consumed.
    pub(super) fn proof_click(
        self,
        name: &str,
        value: &LabelInspection,
        xyz: [u32; 3],
        additive: bool,
    ) -> bool {
        let Some(tool) = self
            .measurement_store()
            .proofread()
            .with_untracked(|state| state.tool)
        else {
            return false;
        };
        if self.annotation_store().tool.get_untracked() != AnnotationTool::Select
            || self
                .proof_layer()
                .is_none_or(|layer| layer.summary.name != name)
        {
            return false;
        }
        let id = value.id;
        match tool {
            // Additive selection is owned by LabelUiState. Keep the ribbon's editing target on
            // the latest identity, then let the caller toggle that identity in the retained set.
            // Calling `select_proof_segment` here would apply its intentional replace semantics.
            ProofTool::Select if additive => return false,
            ProofTool::Select => self.select_proof_segment(name.to_owned(), id),
            ProofTool::Paint => return false,
            ProofTool::Merge => {
                if id == 0 {
                    return true;
                }
                match self
                    .measurement_store()
                    .proofread()
                    .with_untracked(|state| state.merge_first)
                {
                    None => {
                        self.measurement_store()
                            .apply(super::MeasurementCommand::Proofread(
                                super::ProofreadTransition::MergeSourceSelected(id),
                            ));
                        self.select_proof_segment(name.to_owned(), id);
                    }
                    Some(first) if first != id => {
                        self.measurement_store()
                            .apply(super::MeasurementCommand::Proofread(
                                super::ProofreadTransition::MergeSourceCleared,
                            ));
                        self.proof_merge(name.to_owned(), first, id);
                    }
                    Some(_) => {}
                }
            }
            ProofTool::Split => self.add_split_seed(name, id, xyz),
            ProofTool::Detach => {
                if id != 0 {
                    self.proof_detach(name.to_owned(), xyz);
                }
            }
        }
        true
    }

    /// Add a seed at `xyz` (in segment `id`) to the active side.
    pub(super) fn add_split_seed(self, name: &str, id: u64, xyz: [u32; 3]) {
        if id == 0 {
            self.proof_message("Split seeds must lie inside a segment");
            return;
        }
        let segment = self
            .measurement_store()
            .proofread()
            .with_untracked(|state| state.split_segment);
        if segment.is_some_and(|segment| segment != id) {
            self.proof_message(format!(
                "That point is in segment {id}; the split seeds are in segment {}",
                segment.unwrap_or(0)
            ));
            return;
        }
        let first = segment.is_none();
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::SplitSeedAdded {
                    segment: id,
                    xyz,
                    first,
                },
            ));
        if first {
            self.select_proof_segment(name.to_owned(), id);
        }
    }

    /// Start split mode with the point `xyz` of segment `id` as the first A seed.
    pub(super) fn start_split_at(self, name: String, id: u64, xyz: [u32; 3]) {
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::LayerSelected {
                    layer: name.clone(),
                    id: None,
                },
            ));
        self.set_proof_tool(Some(ProofTool::Split));
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::SplitReset { message: None },
            ));
        self.add_split_seed(&name, id, xyz);
    }

    pub(super) fn cancel_split(self) {
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::SplitReset {
                    message: Some("Cancelled".into()),
                },
            ));
    }

    pub(super) fn proof_merge(self, name: String, a: u64, b: u64) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let target = match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapMerge>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: identity.route_name.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proof_message(message),
        };
        let request = SegmentMergeRequest {
            expected_revision: self.proof_revision(&name),
            a,
            b,
        };
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::OperationStarted(None),
            ));
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if self.accepts_workspace_request(&identity) => {
                    let survivor = response.edit.segments.first().copied().unwrap_or(a);
                    if !self.commit_segment_map_status(&identity, &name, response.status) {
                        return;
                    }
                    self.proof_message(format!("Merged {a} and {b} into {survivor}"));
                    self.select_proof_segment(name, survivor);
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.proof_failed(&name, &format!("Merge {a} + {b}"), message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Merge segment `id` into the selected segment.
    pub(super) fn merge_with_selected(self, name: String, id: u64) {
        match self
            .measurement_store()
            .proofread()
            .with_untracked(|state| state.selected)
        {
            Some(selected) if selected != id => self.proof_merge(name, selected, id),
            Some(_) => self.proof_message("That is the selected segment"),
            None => self.proof_message("Select a segment first"),
        }
    }

    pub(super) fn apply_split(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let Some(layer) = self.proof_layer() else {
            return;
        };
        let name = layer.summary.name.clone();
        let (segment, seeds_a, seeds_b) =
            self.measurement_store()
                .proofread()
                .with_untracked(|state| {
                    (
                        state.split_segment,
                        state.seeds_a.clone(),
                        state.seeds_b.clone(),
                    )
                });
        if seeds_a.is_empty() || seeds_b.is_empty() {
            self.proof_message("A split needs at least one A seed and one B seed");
            return;
        }
        let target = match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapSplit>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: identity.route_name.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proof_message(message),
        };
        let zyx = |seeds: Vec<[u32; 3]>| {
            seeds
                .into_iter()
                .map(|[x, y, z]| newvolim_protocol::SegmentSeedRef::Voxel([z, y, x]))
                .collect()
        };
        let request = SegmentSplitRequest {
            expected_revision: self.proof_revision(&name),
            segment,
            seeds_a: zyx(seeds_a),
            seeds_b: zyx(seeds_b),
            t: self.workspace_store().timepoint.get_untracked(),
        };
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::OperationStarted(Some("Splitting…".into())),
            ));
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if self.accepts_workspace_request(&identity) => {
                    if !self.commit_segment_map_status(&identity, &name, response.status.clone()) {
                        return;
                    }
                    self.measurement_store()
                        .apply(super::MeasurementCommand::Proofread(
                            super::ProofreadTransition::SplitReset { message: None },
                        ));
                    self.proof_message(format!(
                        "Split: {} keeps {} fragment(s), new segment {} has {} ({} faces cut)",
                        response.segment_a,
                        response.fragments_a,
                        response.segment_b,
                        response.fragments_b,
                        response.cut_edges
                    ));
                    self.select_proof_segment(name, response.segment_a);
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.proof_failed(&name, "Split", message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(super) fn proof_detach(self, name: String, [x, y, z]: [u32; 3]) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let target = match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapDetach>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: identity.route_name.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proof_message(message),
        };
        let request = SegmentDetachRequest {
            expected_revision: self.proof_revision(&name),
            fragment: None,
            point: Some([z, y, x]),
            t: self.workspace_store().timepoint.get_untracked(),
        };
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::OperationStarted(None),
            ));
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if self.accepts_workspace_request(&identity) => {
                    let new_id = response.edit.segments.first().copied().unwrap_or(0);
                    if !self.commit_segment_map_status(&identity, &name, response.status) {
                        return;
                    }
                    self.proof_message(format!("Detached the fragment into segment {new_id}"));
                    self.select_proof_segment(name, new_id);
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.proof_failed(&name, "Detach", message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Commit a whole pick-and-paint drag as one revision. Target sampling is authoritative on the
    /// server; a locked target is a typed display entity from the active label's identity graph.
    pub(super) fn paint_label_stroke(
        self,
        plane: Plane,
        points: Vec<[f64; 2]>,
        diameter_level_zero: f64,
        sample_xyz: [u32; 3],
    ) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let Some(layer) = self.proof_layer() else {
            self.proof_message("Choose a label layer first");
            return;
        };
        let name = layer.summary.name.clone();
        let (locked, selected, conflict) =
            self.measurement_store()
                .proofread()
                .with_untracked(|state| {
                    (
                        state.paint_lock_target,
                        state.selected,
                        state.paint_conflict,
                    )
                });
        let target = if locked {
            let Some(id) = selected else {
                self.proof_message("Select a label before locking the paint target");
                return;
            };
            let Some(entity) = typed_display_entity(
                &layer.summary,
                id,
                self.workspace_store().timepoint.get_untracked(),
            ) else {
                self.proof_message("This layer has no typed display identity to lock");
                return;
            };
            LabelPaintTarget::Entity { entity }
        } else {
            LabelPaintTarget::PickAtStart
        };
        let request = LabelPaintRequest {
            expected_revision: self.proof_revision(&name),
            plane,
            cut: self.workspace_store().crosshair.get_untracked()[plane.axes().2],
            timepoint: self.workspace_store().timepoint.get_untracked(),
            sample_xyz,
            target,
            diameter_level_zero,
            points,
            conflict_policy: conflict,
        };
        let dataset = identity.route_name.clone();
        let target = match api::route_target::<newvolim_api_contracts::endpoints::LegacyLabelsPaint>(
            &self.origin.get_untracked(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: dataset.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proof_message(message),
        };
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::OperationStarted(Some("Painting label…".into())),
            ));
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if self.accepts_workspace_request(&identity) => {
                    let accepted_revision = self
                        .feature_store()
                        .label_layers()
                        .get_untracked()
                        .iter()
                        .find(|layer| layer.summary.name == name)
                        .and_then(|layer| layer.segment_map.as_ref())
                        .is_some_and(|status| status.revision <= response.revision);
                    if !accepted_revision {
                        return;
                    }
                    self.dispatch_feature(FeatureCommand::SetSegmentMapRevision {
                        layer: LayerId::new(name.clone()),
                        revision: response.revision,
                    });
                    self.proof_message(format!(
                        "Painted {} fragment(s) as {}",
                        response.changed,
                        if response.target_id == 0 {
                            "background".into()
                        } else {
                            format!("ID {}", response.target_id)
                        }
                    ));
                    let inspect =
                        api::route_target::<newvolim_api_contracts::endpoints::LegacyLabelsValue>(
                            &self.origin.get_untracked(),
                            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                                dataset: dataset.clone(),
                                label: name.clone(),
                            },
                            &newvolim_api_contracts::endpoints::LabelValueQuery {
                                x: request.sample_xyz[0],
                                y: request.sample_xyz[1],
                                z: request.sample_xyz[2],
                                t: request.timepoint,
                            },
                        );
                    if let Ok(value) = match inspect {
                        Ok(target) => get_route(&target).await,
                        Err(error) => Err(error.into()),
                    } {
                        if self.accepts_workspace_request(&identity) {
                            self.select_proof_segment(name.clone(), value.id);
                            self.dispatch_feature(FeatureCommand::SelectLabel {
                                layer: LayerId::new(name.clone()),
                                value,
                                additive: false,
                            });
                        }
                    }
                    if !self.accepts_workspace_request(&identity) {
                        return;
                    }
                    self.refresh_segment_maps(false);
                    self.dispatch_feature(FeatureCommand::LabelContentChanged {
                        layer: LayerId::new(name.clone()),
                    });
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.proof_failed(&name, "Paint", message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Undo (`redo == false`) or redo the proofread layer's latest map edit.
    pub(super) fn proof_history(self, redo: bool) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let Some(layer) = self.proof_layer() else {
            return;
        };
        let name = layer.summary.name.clone();
        let request = SegmentUndoRequest {
            expected_revision: self.proof_revision(&name),
        };
        let action = if redo { "Redo" } else { "Undo" };
        self.measurement_store()
            .apply(super::MeasurementCommand::Proofread(
                super::ProofreadTransition::OperationStarted(None),
            ));
        let origin = self.origin.get_untracked();
        let path = newvolim_api_contracts::endpoints::DatasetLabelPath {
            dataset: identity.route_name.clone(),
            label: name.clone(),
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let response = if redo {
                match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapRedo>(
                    &origin, &path, &empty,
                ) {
                    Ok(target) => post_route(&target, &request).await,
                    Err(error) => Err(error.into()),
                }
            } else {
                match api::route_target::<newvolim_api_contracts::endpoints::SegmentMapUndo>(
                    &origin, &path, &empty,
                ) {
                    Ok(target) => post_route(&target, &request).await,
                    Err(error) => Err(error.into()),
                }
            };
            match response {
                Ok(response) if self.accepts_workspace_request(&identity) => {
                    if !self.commit_segment_map_status(&identity, &name, response.status) {
                        return;
                    }
                    let op = format!("{:?}", response.edit.segments);
                    self.proof_message(format!("{action} done (segments {op})"));
                    let selected = self
                        .measurement_store()
                        .proofread()
                        .with_untracked(|state| state.selected);
                    if let Some(selected) = selected {
                        self.select_proof_segment(name, selected);
                    }
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.proof_failed(&name, action, message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Keyboard shortcuts of the Proofread tab; returns whether the key was handled.
    pub(super) fn proof_shortcut(self, ev: &web_sys::KeyboardEvent) -> bool {
        if self.proof_layer().is_none() {
            return false;
        }
        let tool = self
            .measurement_store()
            .proofread()
            .with_untracked(|state| state.tool);
        let key = ev.key();
        let plain = !(ev.ctrl_key() || ev.meta_key() || ev.alt_key());
        if (ev.ctrl_key() || ev.meta_key()) && tool.is_some() {
            if key.eq_ignore_ascii_case("z") {
                self.proof_history(ev.shift_key());
                return true;
            }
            if key.eq_ignore_ascii_case("y") {
                self.proof_history(true);
                return true;
            }
            return false;
        }
        if !plain {
            return false;
        }
        if tool == Some(ProofTool::Split) {
            match key.as_str() {
                "Enter" => {
                    self.apply_split();
                    return true;
                }
                "Escape" => {
                    let pending = self
                        .measurement_store()
                        .proofread()
                        .with_untracked(|state| {
                            !state.seeds_a.is_empty() || !state.seeds_b.is_empty()
                        });
                    if pending {
                        self.cancel_split();
                        return true;
                    }
                }
                "a" | "A" => {
                    self.measurement_store()
                        .apply(super::MeasurementCommand::Proofread(
                            super::ProofreadTransition::SideSelected(SeedSide::A),
                        ));
                    return true;
                }
                "b" | "B" => {
                    self.measurement_store()
                        .apply(super::MeasurementCommand::Proofread(
                            super::ProofreadTransition::SideSelected(SeedSide::B),
                        ));
                    return true;
                }
                _ => {}
            }
        }
        if key == "Escape" && tool == Some(ProofTool::Merge) {
            if self
                .measurement_store()
                .proofread()
                .with_untracked(|state| state.merge_first.is_some())
            {
                self.cancel_split();
                return true;
            }
        }
        if key == "Escape" && tool.is_some() {
            self.set_proof_tool(None);
            return false;
        }
        for candidate in [
            ProofTool::Select,
            ProofTool::Paint,
            ProofTool::Merge,
            ProofTool::Split,
            ProofTool::Detach,
        ] {
            if key.eq_ignore_ascii_case(candidate.key()) {
                self.set_proof_tool(Some(candidate));
                return true;
            }
        }
        if key.eq_ignore_ascii_case("f") {
            if let Some(name) = self.proof_layer().map(|layer| layer.summary.name) {
                let value = self
                    .feature_store()
                    .label_layers()
                    .get_untracked()
                    .into_iter()
                    .find(|layer| layer.summary.name == name)
                    .is_some_and(|layer| !layer.show_fragments);
                self.dispatch_feature(FeatureCommand::SetShowFragments {
                    layer: LayerId::new(name),
                    value,
                });
                return true;
            }
        }
        false
    }
}

/// The Proofread ribbon tab.
#[component]
pub fn ProofreadTab() -> impl IntoView {
    let session = expect_context::<Session>();
    let state = session.measurement_store().proofread();
    let layers = move || session.feature_store().label_layers().get();
    let current = move || {
        let wanted = state.with(|s| s.layer.clone());
        Session::pick_proof_layer(
            &session.feature_store().label_layers().get(),
            wanted.as_deref(),
        )
    };
    // A normal image click can select a visible label before the Mask layer chooser has
    // followed it. Display actions should follow that real selection instead of silently acting
    // on an unselected layer.
    let selected_layer = move || {
        current()
            .filter(|layer| layer.selected.is_some())
            .or_else(|| layers().into_iter().find(|layer| layer.selected.is_some()))
    };
    let can_split = move || {
        current().is_some_and(|layer| {
            (layer.summary.has_segment_map || layer.segment_map.as_ref().is_some_and(|m| m.present))
                && (layer.summary.has_region_graph
                    || layer.segment_map.as_ref().is_some_and(|m| m.region_graph))
        })
    };
    let can_edit_map = move || {
        current().is_some_and(|layer| {
            layer.summary.has_segment_map
                || layer.segment_map.as_ref().is_some_and(|map| map.present)
        })
    };
    // `ProofreadState::selected` predates per-layer inspection state. Treat it as the fallback
    // for the active layer so old selection routes and the newer 2D outline/3D path cannot
    // disagree about whether a mask is selected.
    let active_selection = move || {
        if let Some(layer) = selected_layer() {
            let id = layer.selected.as_ref().map(|selected| selected.id)?;
            return Some((layer, id));
        }
        let layer = current()?;
        let id = state.with(|state| state.selected)?;
        Some((layer, id))
    };
    let tool_button = move |tool: ProofTool| {
        view! {
            <button class="tool-button" title=tool.title() aria-label=tool.label()
                disabled=move || session.readonly() && tool != ProofTool::Select
                    || (!matches!(tool, ProofTool::Select | ProofTool::Paint) && !can_edit_map())
                    || (tool == ProofTool::Split && !can_split())
                class:active=move || state.with(|s| s.tool == Some(tool))
                    && session.annotation_store().tool.get() == AnnotationTool::Select
                on:click=move |_| {
                    let active = state.with_untracked(|s| s.tool == Some(tool));
                    session.set_proof_tool(if active { None } else { Some(tool) });
                }>{tool.label()}</button>
        }
    };
    view! {
        <Show when=move || { layers().len() > 1 }>
            <RibbonGroupView label="Layer">
                <select aria-label="Label layer" on:change=move |ev| {
                    let name = event_target_value(&ev);
                    let selected = session.feature_store().label_layers().with_untracked(|layers| {
                        layers.iter().find(|layer| layer.summary.name == name)
                            .and_then(|layer| layer.selected.as_ref().map(|selected| selected.id))
                    });
                    session.measurement_store().apply(super::MeasurementCommand::Proofread(
                        super::ProofreadTransition::LayerSelected { layer: name.clone(), id: selected },
                    ));
                    session.dispatch_feature(FeatureCommand::SetVisible { layer: LayerId::new(name), value: true });
                }>
                    {move || {
                        let selected = current().map(|layer| layer.summary.name);
                        layers().into_iter().map(|layer| {
                            let name = layer.summary.name.clone();
                            let is = selected.as_deref() == Some(name.as_str());
                            view! { <option value=name.clone() prop:selected=is>{name.clone()}</option> }
                        }).collect_view()
                    }}
                </select>
            </RibbonGroupView>
        </Show>
        <RibbonGroupView label="Tools">
            {[ProofTool::Select, ProofTool::Paint, ProofTool::Merge, ProofTool::Split, ProofTool::Detach]
                .into_iter().map(tool_button).collect_view()}
        </RibbonGroupView>
        <Show when=move || state.with(|s| s.tool == Some(ProofTool::Paint))>
            <RibbonGroupView label="Brush">
                <label class="sam-brush-size" title="Brush diameter in screen pixels">
                    "Size"
                    <input type="range" min="2" max="256" step="1"
                        prop:value=move || state.with(|s| s.paint_diameter.to_string())
                        on:input=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                            session.measurement_store().apply(super::MeasurementCommand::Proofread(super::ProofreadTransition::BrushDiameterSet(value)));
                        } }/>
                    <input class="sam-brush-number" type="number" min="2" max="512" step="1"
                        prop:value=move || format!("{:.0}", state.with(|s| s.paint_diameter))
                        on:change=move |ev| { if let Ok(value)=event_target_value(&ev).parse::<f64>() {
                            session.measurement_store().apply(super::MeasurementCommand::Proofread(super::ProofreadTransition::BrushDiameterSet(value)));
                        } }/>
                </label>
                <label title="Keep painting the selected label when a stroke starts elsewhere">
                    <input type="checkbox" prop:checked=move || state.with(|s| s.paint_lock_target)
                        on:change=move |ev| session.measurement_store().apply(super::MeasurementCommand::Proofread(super::ProofreadTransition::PaintLockSet(event_target_checked(&ev))))/>
                    "Lock target"
                </label>
                <select aria-label="Paint overlap policy" title="What happens when the brush crosses another label"
                    on:change=move |ev| session.measurement_store().apply(super::MeasurementCommand::Proofread(super::ProofreadTransition::PaintConflictSet(if event_target_value(&ev) == "preserve" {
                        LabelPaintConflictPolicy::PreserveExisting
                    } else { LabelPaintConflictPolicy::Overwrite })))>
                    <option value="overwrite" prop:selected=move || state.with(|s| s.paint_conflict == LabelPaintConflictPolicy::Overwrite)>"Overwrite"</option>
                    <option value="preserve" prop:selected=move || state.with(|s| s.paint_conflict == LabelPaintConflictPolicy::PreserveExisting)>"Protect objects"</option>
                </select>
            </RibbonGroupView>
        </Show>
        <Show when=move || state.with(|s| s.tool == Some(ProofTool::Split))>
            <RibbonGroupView label="Split">
                <button class="tool-button proof-seed-a" title="Clicks add part A seeds (A)"
                    class:active=move || state.with(|s| s.side == SeedSide::A)
                    on:click=move |_| session.measurement_store().apply(super::MeasurementCommand::Proofread(super::ProofreadTransition::SideSelected(SeedSide::A)))>
                    {move || format!("A ({})", state.with(|s| s.seeds_a.len()))}</button>
                <button class="tool-button proof-seed-b" title="Clicks add part B seeds (B)"
                    class:active=move || state.with(|s| s.side == SeedSide::B)
                    on:click=move |_| session.measurement_store().apply(super::MeasurementCommand::Proofread(super::ProofreadTransition::SideSelected(SeedSide::B)))>
                    {move || format!("B ({})", state.with(|s| s.seeds_b.len()))}</button>
                <button class="tool-button" title="Split the segment between the A and B seeds (Enter)"
                    disabled=move || state.with(|s| s.busy || s.seeds_a.is_empty() || s.seeds_b.is_empty())
                    on:click=move |_| session.apply_split()>"Apply"</button>
                <button class="tool-button" title="Clear the seeds (Esc)"
                    on:click=move |_| session.cancel_split()>"Cancel"</button>
            </RibbonGroupView>
        </Show>
        <RibbonGroupView label="History">
            <button class="tool-button" title="Undo the latest map edit (Ctrl+Z while a label editing tool is active)"
                aria-label="Undo map edit"
                disabled=move || session.readonly() || !current().and_then(|l| l.segment_map).is_some_and(|m| m.can_undo)
                on:click=move |_| session.proof_history(false)>"↶ Undo"</button>
            <button class="tool-button" title="Redo the latest undone map edit (Ctrl+Shift+Z / Ctrl+Y)"
                aria-label="Redo map edit"
                disabled=move || session.readonly() || !current().and_then(|l| l.segment_map).is_some_and(|m| m.can_redo)
                on:click=move |_| session.proof_history(true)>"↷ Redo"</button>
        </RibbonGroupView>
        <RibbonGroupView label="Selected label">
            <div class="proof-selection" aria-live="polite">
                {move || {
                    match active_selection() {
                        Some((layer, id)) => format!("{} · ID {id}", layer.summary.name),
                        None => "no label layer".into(),
                    }
                }}
            </div>
        </RibbonGroupView>
        <RibbonGroupView label="Status">
            <div class="proof-status" aria-live="polite">
                <span>{move || {
                    let selection = active_selection();
                    let status_layer = selection
                        .as_ref()
                        .map(|(layer, _)| layer.clone())
                        .or_else(current);
                    let revision = status_layer
                        .as_ref()
                        .and_then(|layer| layer.segment_map.as_ref())
                        .map(|map| map.revision);
                    let selected = selection.as_ref().map(|(_, id)| *id);
                    let fragments = state.with(|state| {
                        (state.selected == selected).then_some(state.selected_fragments).flatten()
                    });
                    if revision.is_none() {
                        return selected.map_or_else(
                            || "no selection".into(),
                            |id| format!("ID {id} · direct label"),
                        );
                    }
                    let revision = revision.map_or("–".into(), |r| r.to_string());
                    match (selected, fragments) {
                        (None, _) => format!("rev {revision} · no selection"),
                        (Some(_), None) => format!("rev {revision} · loading fragment count…"),
                        (Some(_), Some(1)) => format!("rev {revision} · 1 fragment"),
                        (Some(_), Some(count)) => format!("rev {revision} · {count} fragments"),
                    }
                }}</span>
                <span class="proof-message">{move || state.with(|s| s.message.clone().unwrap_or_default())}</span>
            </div>
        </RibbonGroupView>
    }
}

/// [`ribbon::RibbonGroup`]'s markup, usable from this module.
#[component]
fn RibbonGroupView(label: &'static str, children: Children) -> impl IntoView {
    view! {
        <div class="ribbon-group">
            <div class="ribbon-group-body">{children()}</div>
            <div class="ribbon-group-label">{label}</div>
        </div>
    }
}
