use super::Session;
use crate::app::features::labels::proofread::{
    conflict_message, typed_display_entity, ProofContext, ProofTool, ProofreadState, SeedSide,
};
use crate::app::services::feature_store::{FeatureCommand, LayerId};
use crate::app::services::http_client::{get_route, post_route};
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    LabelInspection, LabelPaintRequest, LabelPaintTarget, OrthogonalPlane as Plane,
    SegmentDetachRequest, SegmentMergeRequest, SegmentSplitRequest, SegmentUndoRequest,
};
impl Session {
    fn proof_failed(self, name: &str, action: &str, message: String) {
        let text = conflict_message(action, &message);
        self.proofread.message(text.clone());
        self.shell.fail(text);
        let _ = name;
        self.refresh_segment_maps(false);
    }

    /// Select mask `id`; mapped layers also fetch the segment's fragment count.
    pub(in crate::app) fn select_proof_segment(self, name: String, id: u64) {
        let has_map = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .iter()
            .any(|layer| {
                layer.summary.name == name
                    && (layer.summary.has_segment_map
                        || layer.segment_map.as_ref().is_some_and(|map| map.present))
            });
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::TargetSelected {
                    layer: LayerId::new(name.clone()),
                    id: (id != 0).then_some(id),
                    has_map,
                },
            ),
        );
        if id == 0 {
            self.dispatch_feature(FeatureCommand::ClearLabelSelection {
                layer: LayerId::new(name.clone()),
            });
        } else if let Some(layer) = self
            .resources
            .features()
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
                            self.resources.workspace().timepoint.get_untracked(),
                        ),
                        related_entities: Default::default(),
                    },
                });
            }
        }
        if id == 0 {
            self.shell.status("No label at this position");
            return;
        }
        self.shell.status(if has_map {
            format!("Selected {name} · segment {id}")
        } else {
            format!("Selected {name} · ID {id}")
        });
        if !has_map {
            return;
        }
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentInfoRoute,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelSegmentPath {
                dataset: context.dataset().to_owned(),
                label: name.clone(),
                segment: id,
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proofread.message(message),
        };
        let Some(layer_id) = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .into_iter()
            .find(|layer| layer.summary.name == name)
            .map(|layer| layer.id().clone())
        else {
            return;
        };
        let content_revision = self
            .resources
            .features()
            .label_content_revision()
            .get_untracked();
        spawn_local(async move {
            match get_route(&target).await {
                Ok(info)
                    if context.accepts()
                        && self
                            .resources
                            .features()
                            .label_content_revision()
                            .get_untracked()
                            == content_revision
                        && self
                            .resources
                            .features()
                            .label_layers()
                            .get_untracked()
                            .iter()
                            .any(|layer| layer.id() == &layer_id) =>
                {
                    self.resources
                        .measurements()
                        .apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(
                            crate::app::services::measurement_store::ProofreadTransition::FragmentCountResolved {
                                layer: layer_id,
                                id: info.segment,
                                count: info.fragment_count,
                            },
                        ))
                }
                Ok(_) => {}
                Err(message) if context.accepts() => self
                    .proofread
                    .message(format!("Fragment count unavailable: {message}")),
                Err(_) => {}
            }
        });
    }

    /// Reflect the latest member of a multi-selection in the Mask ribbon without replacing the
    /// retained label selection set.
    pub(in crate::app) fn sync_proof_selection_target(self, name: &str, id: Option<u64>) {
        let has_map = self
            .resources
            .features()
            .label_layers()
            .get_untracked()
            .iter()
            .any(|layer| {
                layer.summary.name == name
                    && (layer.summary.has_segment_map
                        || layer.segment_map.as_ref().is_some_and(|map| map.present))
            });
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::TargetSelected {
                    layer: LayerId::new(name),
                    id,
                    has_map,
                },
            ),
        );
        self.shell.status(match id {
            None => "No label selected".into(),
            Some(id) if has_map => format!("Selected {name} · segment {id}"),
            Some(id) => format!("Selected {name} · ID {id}"),
        });
    }

    /// Show only segment `id` of label `name`.
    pub(in crate::app) fn isolate_proof_segment(self, name: String, id: u64) {
        self.select_proof_segment(name.clone(), id);
        self.dispatch_feature(FeatureCommand::SetIsolate {
            layer: LayerId::new(name),
            value: true,
        });
    }

    /// A click on the proofread layer while a proofreading tool is active. Returns whether the
    /// click was consumed.
    pub(in crate::app) fn proof_click(
        self,
        name: &str,
        value: &LabelInspection,
        xyz: [u32; 3],
        additive: bool,
    ) -> bool {
        let Some(tool) = self
            .resources
            .measurements()
            .proofread()
            .with_untracked(|state| state.tool)
        else {
            return false;
        };
        if self.resources.annotations().tool.get_untracked() != AnnotationTool::Select
            || self
                .proofread
                .layer()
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
                    .resources
                    .measurements()
                    .proofread()
                    .with_untracked(|state| state.merge_first)
                {
                    None => {
                        self.resources.measurements().apply(
                            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                                crate::app::services::measurement_store::ProofreadTransition::MergeSourceSelected(id),
                            ),
                        );
                        self.select_proof_segment(name.to_owned(), id);
                    }
                    Some(first) if first != id => {
                        self.resources.measurements().apply(
                            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                                crate::app::services::measurement_store::ProofreadTransition::MergeSourceCleared,
                            ),
                        );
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
    pub(in crate::app) fn add_split_seed(self, name: &str, id: u64, xyz: [u32; 3]) {
        if id == 0 {
            self.proofread
                .message("Split seeds must lie inside a segment");
            return;
        }
        let segment = self
            .resources
            .measurements()
            .proofread()
            .with_untracked(|state| state.split_segment);
        if segment.is_some_and(|segment| segment != id) {
            self.proofread.message(format!(
                "That point is in segment {id}; the split seeds are in segment {}",
                segment.unwrap_or(0)
            ));
            return;
        }
        let first = segment.is_none();
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::SplitSeedAdded {
                    segment: id,
                    xyz,
                    first,
                },
            ),
        );
        if first {
            self.select_proof_segment(name.to_owned(), id);
        }
    }

    /// Start split mode with the point `xyz` of segment `id` as the first A seed.
    pub(in crate::app) fn start_split_at(self, name: String, id: u64, xyz: [u32; 3]) {
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::LayerSelected {
                    layer: LayerId::new(name.clone()),
                },
            ),
        );
        self.proofread.set_tool(Some(ProofTool::Split));
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::SplitReset {
                    message: None,
                },
            ),
        );
        self.add_split_seed(&name, id, xyz);
    }

    pub(in crate::app) fn cancel_split(self) {
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::SplitReset {
                    message: Some("Cancelled".into()),
                },
            ),
        );
    }

    pub(in crate::app) fn proof_merge(self, name: String, a: u64, b: u64) {
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentMapMerge,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: context.dataset().to_owned(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proofread.message(message),
        };
        let request = SegmentMergeRequest {
            expected_revision: self.proofread.revision(&name),
            a,
            b,
        };
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::OperationStarted(
                    None,
                ),
            ),
        );
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if context.accepts() => {
                    let survivor = response.edit.segments.first().copied().unwrap_or(a);
                    if !self.commit_segment_map_status(context.identity(), &name, response.status) {
                        return;
                    }
                    self.proofread
                        .message(format!("Merged {a} and {b} into {survivor}"));
                    self.select_proof_segment(name, survivor);
                }
                Ok(_) => {}
                Err(message) if context.accepts() => {
                    self.proof_failed(&name, &format!("Merge {a} + {b}"), message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Merge segment `id` into the selected segment.
    pub(in crate::app) fn merge_with_selected(self, name: String, id: u64) {
        match self.proofread.selected_id() {
            Some(selected) if selected != id => self.proof_merge(name, selected, id),
            Some(_) => self.proofread.message("That is the selected segment"),
            None => self.proofread.message("Select a segment first"),
        }
    }

    pub(in crate::app) fn apply_split(self) {
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let Some(layer) = self.proofread.layer() else {
            return;
        };
        let name = layer.summary.name.clone();
        let (segment, seeds_a, seeds_b) =
            self.resources
                .measurements()
                .proofread()
                .with_untracked(|state| {
                    (
                        state.split_segment,
                        state.seeds_a.clone(),
                        state.seeds_b.clone(),
                    )
                });
        if seeds_a.is_empty() || seeds_b.is_empty() {
            self.proofread
                .message("A split needs at least one A seed and one B seed");
            return;
        }
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentMapSplit,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: context.dataset().to_owned(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proofread.message(message),
        };
        let zyx = |seeds: Vec<[u32; 3]>| {
            seeds
                .into_iter()
                .map(|[x, y, z]| newvolim_protocol::SegmentSeedRef::Voxel([z, y, x]))
                .collect()
        };
        let request = SegmentSplitRequest {
            expected_revision: self.proofread.revision(&name),
            segment,
            seeds_a: zyx(seeds_a),
            seeds_b: zyx(seeds_b),
            t: self.resources.workspace().timepoint.get_untracked(),
        };
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::OperationStarted(
                    Some("Splitting…".into()),
                ),
            ),
        );
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if context.accepts() => {
                    if !self.commit_segment_map_status(
                        context.identity(),
                        &name,
                        response.status.clone(),
                    ) {
                        return;
                    }
                    self.resources
                        .measurements()
                        .apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(
                            crate::app::services::measurement_store::ProofreadTransition::SplitReset { message: None },
                        ));
                    self.proofread.message(format!(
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
                Err(message) if context.accepts() => {
                    self.proof_failed(&name, "Split", message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn proof_detach(self, name: String, [x, y, z]: [u32; 3]) {
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::SegmentMapDetach,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: context.dataset().to_owned(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proofread.message(message),
        };
        let request = SegmentDetachRequest {
            expected_revision: self.proofread.revision(&name),
            fragment: None,
            point: Some([z, y, x]),
            t: self.resources.workspace().timepoint.get_untracked(),
        };
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::OperationStarted(
                    None,
                ),
            ),
        );
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if context.accepts() => {
                    let new_id = response.edit.segments.first().copied().unwrap_or(0);
                    if !self.commit_segment_map_status(context.identity(), &name, response.status) {
                        return;
                    }
                    self.proofread
                        .message(format!("Detached the fragment into segment {new_id}"));
                    self.select_proof_segment(name, new_id);
                }
                Ok(_) => {}
                Err(message) if context.accepts() => {
                    self.proof_failed(&name, "Detach", message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Commit a whole pick-and-paint drag as one revision. Target sampling is authoritative on the
    /// server; a locked target is a typed display entity from the active label's identity graph.
    pub(in crate::app) fn paint_label_stroke(
        self,
        plane: Plane,
        points: Vec<[f64; 2]>,
        diameter_level_zero: f64,
        sample_xyz: [u32; 3],
    ) {
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let Some(layer) = self.proofread.layer() else {
            self.proofread.message("Choose a label layer first");
            return;
        };
        let name = layer.summary.name.clone();
        let (locked, conflict) = self
            .resources
            .measurements()
            .proofread()
            .with_untracked(|state| (state.paint_lock_target, state.paint_conflict));
        let selected = self.proofread.selected_id();
        let target = if locked {
            let Some(id) = selected else {
                self.proofread
                    .message("Select a label before locking the paint target");
                return;
            };
            let Some(entity) = typed_display_entity(
                &layer.summary,
                id,
                self.resources.workspace().timepoint.get_untracked(),
            ) else {
                self.proofread
                    .message("This layer has no typed display identity to lock");
                return;
            };
            LabelPaintTarget::Entity { entity }
        } else {
            LabelPaintTarget::PickAtStart
        };
        let request = LabelPaintRequest {
            expected_revision: self.proofread.revision(&name),
            plane,
            cut: self.resources.workspace().crosshair.get_untracked()[plane.axes().2],
            timepoint: self.resources.workspace().timepoint.get_untracked(),
            sample_xyz,
            target,
            diameter_level_zero,
            points,
            conflict_policy: conflict,
        };
        let dataset = context.dataset().to_owned();
        let target = match crate::transport::core::route_target::<
            newvolim_api_contracts::endpoints::LabelsPaint,
        >(
            context.origin(),
            &newvolim_api_contracts::endpoints::DatasetLabelPath {
                dataset: dataset.clone(),
                label: name.clone(),
            },
            &newvolim_protocol::NoParameters {},
        ) {
            Ok(target) => target,
            Err(message) => return self.proofread.message(message),
        };
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::OperationStarted(
                    Some("Painting label…".into()),
                ),
            ),
        );
        spawn_local(async move {
            match post_route(&target, &request).await {
                Ok(response) if context.accepts() => {
                    let accepted_revision = self
                        .resources
                        .features()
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
                    self.proofread.message(format!(
                        "Painted {} fragment(s) as {}",
                        response.changed,
                        if response.target_id == 0 {
                            "background".into()
                        } else {
                            format!("ID {}", response.target_id)
                        }
                    ));
                    let inspect = crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::LabelsValue,
                    >(
                        context.origin(),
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
                        if context.accepts() {
                            self.select_proof_segment(name.clone(), value.id);
                            self.dispatch_feature(FeatureCommand::SelectLabel {
                                layer: LayerId::new(name.clone()),
                                value,
                                additive: false,
                            });
                        }
                    }
                    if !context.accepts() {
                        return;
                    }
                    self.refresh_segment_maps(false);
                    self.dispatch_feature(FeatureCommand::LabelContentChanged {
                        layer: LayerId::new(name.clone()),
                    });
                }
                Ok(_) => {}
                Err(message) if context.accepts() => {
                    self.proof_failed(&name, "Paint", message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Undo (`redo == false`) or redo the proofread layer's latest map edit.
    pub(in crate::app) fn proof_history(self, redo: bool) {
        let Some(context) = self.workspace_requests.context() else {
            return;
        };
        let Some(layer) = self.proofread.layer() else {
            return;
        };
        let name = layer.summary.name.clone();
        let request = SegmentUndoRequest {
            expected_revision: self.proofread.revision(&name),
        };
        let action = if redo { "Redo" } else { "Undo" };
        self.resources.measurements().apply(
            crate::app::services::measurement_store::MeasurementCommand::Proofread(
                crate::app::services::measurement_store::ProofreadTransition::OperationStarted(
                    None,
                ),
            ),
        );
        let origin = context.origin().to_owned();
        let path = newvolim_api_contracts::endpoints::DatasetLabelPath {
            dataset: context.dataset().to_owned(),
            label: name.clone(),
        };
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let response = if redo {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SegmentMapRedo,
                >(&origin, &path, &empty)
                {
                    Ok(target) => post_route(&target, &request).await,
                    Err(error) => Err(error.into()),
                }
            } else {
                match crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SegmentMapUndo,
                >(&origin, &path, &empty)
                {
                    Ok(target) => post_route(&target, &request).await,
                    Err(error) => Err(error.into()),
                }
            };
            match response {
                Ok(response) if context.accepts() => {
                    if !self.commit_segment_map_status(context.identity(), &name, response.status) {
                        return;
                    }
                    let op = format!("{:?}", response.edit.segments);
                    self.proofread
                        .message(format!("{action} done (segments {op})"));
                    let selected = self.proofread.selected_id();
                    if let Some(selected) = selected {
                        self.select_proof_segment(name, selected);
                    }
                }
                Ok(_) => {}
                Err(message) if context.accepts() => {
                    self.proof_failed(&name, action, message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    /// Keyboard shortcuts of the Proofread tab; returns whether the key was handled.
    pub(in crate::app) fn proof_shortcut(self, ev: &web_sys::KeyboardEvent) -> bool {
        if self.proofread.layer().is_none() {
            return false;
        }
        let tool = self
            .resources
            .measurements()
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
                    let pending =
                        self.resources
                            .measurements()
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
                    self.resources
                        .measurements()
                        .apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(
                            crate::app::services::measurement_store::ProofreadTransition::SideSelected(SeedSide::A),
                        ));
                    return true;
                }
                "b" | "B" => {
                    self.resources
                        .measurements()
                        .apply(crate::app::services::measurement_store::MeasurementCommand::Proofread(
                            crate::app::services::measurement_store::ProofreadTransition::SideSelected(SeedSide::B),
                        ));
                    return true;
                }
                _ => {}
            }
        }
        if key == "Escape" && tool == Some(ProofTool::Merge) {
            if self
                .resources
                .measurements()
                .proofread()
                .with_untracked(|state| state.merge_first.is_some())
            {
                self.cancel_split();
                return true;
            }
        }
        if key == "Escape" && tool.is_some() {
            self.proofread.set_tool(None);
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
                self.proofread.set_tool(Some(candidate));
                return true;
            }
        }
        if key.eq_ignore_ascii_case("f") {
            if let Some(name) = self.proofread.layer().map(|layer| layer.summary.name) {
                let value = self
                    .resources
                    .features()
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
