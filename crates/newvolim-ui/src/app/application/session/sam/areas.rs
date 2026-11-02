//! SAM work-area operations.
use super::super::Session;
use crate::app::services::annotation_store::AnnotationCommand;
use crate::app::services::http_client::{delete_route, get_route_bytes, patch_route, post_route};
use crate::dataset_workspace::DatasetCommand;
use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::{
    decode_sam_preview_binary, AnnotationClassDefinition, AnnotationDataSplit,
    AnnotationSnapshotCreate, AnnotationSnapshotSelection, OrthogonalPlane as Plane, SamPromptSet,
    SamWorkAreaCreate, SamWorkAreaUpdate,
};
use std::collections::HashMap;

impl Session {
    pub(in crate::app) fn create_sam_training_snapshot(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let Some(dataset) = self.identity.dataset().get_untracked() else {
            return;
        };
        let schema = self.resources.segmentation().label_schema().get_untracked();
        let mut latest = HashMap::new();
        for area in self.resources.segmentation().work_areas().get_untracked() {
            for result in area.published_results {
                if result.label_schema_revision_id.as_deref() == Some(schema.revision_id.as_str())
                    && result.annotation_class.is_some()
                    && !result.final_mask_sha256.is_empty()
                {
                    latest.insert(
                        (area.id.clone(), result.result_name.clone(), result.label_id),
                        AnnotationSnapshotSelection {
                            work_area_id: area.id.clone(),
                            result_name: result.result_name,
                            label_id: result.label_id,
                            split: AnnotationDataSplit::Train,
                        },
                    );
                }
            }
        }
        let mut selections = latest.into_values().collect::<Vec<_>>();
        selections.sort_by(|left, right| {
            left.work_area_id
                .cmp(&right.work_area_id)
                .then(left.result_name.cmp(&right.result_name))
                .then(left.label_id.cmp(&right.label_id))
        });
        if selections.is_empty() {
            self.fail("Save at least one named SAM label before creating a training set");
            return;
        }
        // Keep small annotation sets useful. At five objects and above, reserve every fifth
        // deterministic sample for validation so evaluation does not silently reuse all training
        // objects.
        if selections.len() >= 5 {
            for (index, selection) in selections.iter_mut().enumerate() {
                if (index + 1) % 5 == 0 {
                    selection.split = AnnotationDataSplit::Validation;
                }
            }
        }
        let suggested = format!("{} annotations", selections.len());
        let Some(name) = window()
            .prompt_with_message_and_default("Name this immutable training set", &suggested)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let request = AnnotationSnapshotCreate {
            name,
            label_schema: schema,
            selections,
            split_seed: 0,
            selection_query: Some("all accepted named SAM results in the current schema".into()),
        };
        let origin = self.identity.origin().get_untracked();
        self.set_ui_status("Creating immutable training set…");
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::AnnotationSnapshotsCreate,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(snapshot) => {
                    if !self.workspace_requests.accepts(&identity) {
                        return;
                    }
                    self.set_ui_status(format!(
                        "Training set ‘{}’ created with {} labels",
                        snapshot.name,
                        snapshot.samples.len()
                    ));
                    self.refresh_annotation_snapshots(dataset);
                }
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn select_sam_work_area(self, id: Option<String>) {
        let selected = id.and_then(|id| {
            self.resources
                .segmentation()
                .work_areas()
                .get_untracked()
                .into_iter()
                .find(|area| area.id == id)
        });
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::WorkAreaActivated(
                selected.clone(),
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::CorrectionsLoaded(
                Vec::new(),
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::CorrectionRedoLoaded(
                Vec::new(),
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PromptHistoryCleared,
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                HashMap::new(),
            ),
        );
        if let Some(area) = selected {
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::ModelSelected(
                    area.model_revision_id.clone(),
                ),
            );
            if let (Some(schema), Some(class_id)) =
                (area.label_schema.clone(), area.active_class_id)
            {
                self.resources
                    .segmentation()
                    .apply(crate::app::services::segmentation_store::SegmentationCommand::LabelSchemaChanged(schema));
                self.resources.segmentation().apply(
                    crate::app::services::segmentation_store::SegmentationCommand::ActiveClassChanged(class_id),
                );
            }
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::PromptsRestored(
                    area.prompts.clone(),
                ),
            );
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(
                    Some(area.mask.clone()),
                ),
            );
            self.resources
                .workspace()
                .commands()
                .dispatch(DatasetCommand::TimepointSelected(area.timepoint));
            let mut focus = self.resources.workspace().focus.get_untracked();
            focus[area.plane.axes().2] = f64::from(area.z);
            self.set_focus(focus);
            self.resources
                .annotations()
                .dispatch(AnnotationCommand::SelectTool(AnnotationTool::SamPositive));
            self.set_ui_status(format!("SAM work area: {}", area.name));
            if area.preview.is_some() {
                let Some(identity) = self.workspace_requests.identity() else {
                    return;
                };
                let segmentation = self.resources.segmentation();
                let id = area.id;
                spawn_local(async move {
                    let empty = newvolim_protocol::NoParameters {};
                    let target = crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::SamWorkAreaPreview,
                    >(
                        &identity.origin,
                        &newvolim_api_contracts::endpoints::DatasetItemPath {
                            dataset: identity.route_name.clone(),
                            id: id.clone(),
                        },
                        &empty,
                    );
                    if let Ok(bytes) = match target {
                        Ok(target) => get_route_bytes(&target).await,
                        Err(error) => Err(error.into()),
                    } {
                        if let Ok(preview) = decode_sam_preview_binary(&bytes) {
                            if self.workspace_requests.accepts(&identity)
                                && segmentation
                                    .work_area()
                                    .get_untracked()
                                    .as_ref()
                                    .is_some_and(|area| area.id == id)
                            {
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::CandidateSelected(
                                        preview.selected_candidate,
                                    ),
                                );
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(Some(preview)),
                                );
                            }
                        }
                    }
                });
            }
        } else {
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(
                    None,
                ),
            );
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::PromptsRestored(
                    SamPromptSet {
                        revision: 0,
                        z: self.resources.workspace().crosshair.get_untracked()[2],
                        points: Vec::new(),
                        boxes: Vec::new(),
                        mask_strokes: Vec::new(),
                        mask_session: None,
                    },
                ),
            );
        }
    }

    pub(in crate::app) fn create_sam_work_area(self, plane: Plane, points: [[f64; 2]; 2]) {
        let (Some(dataset), Some(shape)) = (
            self.identity.dataset().get_untracked(),
            self.resources.workspace().voxel_shape.get_untracked(),
        ) else {
            return;
        };
        let (h_axis, v_axis, cut_axis) = plane.axes();
        let bounds = [
            points[0][0].min(points[1][0]).floor().max(0.0) as u32,
            points[0][1].min(points[1][1]).floor().max(0.0) as u32,
            points[0][0]
                .max(points[1][0])
                .ceil()
                .clamp(0.0, f64::from(shape[h_axis])) as u32,
            points[0][1]
                .max(points[1][1])
                .ceil()
                .clamp(0.0, f64::from(shape[v_axis])) as u32,
        ];
        if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            return;
        }
        let suggested = format!(
            "Area {}",
            self.resources
                .segmentation()
                .work_areas()
                .get_untracked()
                .len()
                + 1
        );
        let name = window()
            .prompt_with_message_and_default("Name this SAM work area", &suggested)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let Some(name) = name else {
            self.resources
                .annotations()
                .dispatch(AnnotationCommand::ClearDraft);
            return;
        };
        let request = SamWorkAreaCreate {
            name,
            timepoint: self.resources.workspace().timepoint.get_untracked(),
            plane,
            z: self.resources.workspace().crosshair.get_untracked()[cut_axis],
            bounds,
            image_recipe: self.sam_image_recipe(),
            model_revision_id: self
                .resources
                .segmentation()
                .model_revision_id()
                .get_untracked(),
            label_schema: Some(self.resources.segmentation().label_schema().get_untracked()),
            active_class_id: Some(
                self.resources
                    .segmentation()
                    .active_class_id()
                    .get_untracked(),
            ),
        };
        let origin = self.identity.origin().get_untracked();
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(true),
        );
        self.set_ui_status("Creating SAM work area…");
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let annotations = self.resources.annotations();
        let segmentation = self.resources.segmentation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamWorkAreaCreate,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(area) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    annotations.dispatch(AnnotationCommand::ClearDraft);
                    segmentation
                        .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
                    segmentation
                        .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreaAdded(area.clone()));
                    self.select_sam_work_area(Some(area.id));
                }
                Err(message) => {
                    if !self.workspace_requests.accepts(&request_identity) {
                        return;
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    annotations.dispatch(AnnotationCommand::ClearDraft);
                    self.fail(message.to_string());
                }
            }
        });
    }

    pub(in crate::app) fn delete_sam_work_area_by_id(self, id: String) {
        let (Some(dataset), Some(area)) = (
            self.identity.dataset().get_untracked(),
            self.resources
                .segmentation()
                .work_areas()
                .get_untracked()
                .into_iter()
                .find(|area| area.id == id),
        ) else {
            return;
        };
        if !window()
            .confirm_with_message(&format!(
                "Delete SAM work area ‘{}’? Published segmentations are retained.",
                area.name
            ))
            .unwrap_or(false)
        {
            return;
        }
        // Remove the area before waiting for the request. On large 3D datasets the browser may
        // have many tile requests ahead of this mutation, and leaving the area clickable makes a
        // successful first click look ignored and invites duplicate DELETE requests.
        let deleted_active = self
            .resources
            .segmentation()
            .work_area()
            .get_untracked()
            .is_some_and(|selected| selected.id == area.id);
        let previous_tool = self.resources.annotations().tool.get_untracked();
        self.resources
            .segmentation()
            .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::WorkAreaRemoved(
                area.id.clone(),
            ),
        );
        if deleted_active {
            self.select_sam_work_area(None);
            self.resources
                .annotations()
                .dispatch(AnnotationCommand::SelectTool(AnnotationTool::SamArea));
        }
        self.shell
            .status(format!("Deleting SAM work area ‘{}’…", area.name));
        let origin = self.identity.origin().get_untracked();
        let request_identity = self.workspace_requests.identity();
        let annotations = self.resources.annotations();
        let segmentation = self.resources.segmentation();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamWorkAreaDelete,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: dataset.clone(),
                    id: area.id.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(_) => {
                    if request_identity
                        .as_ref()
                        .is_none_or(|identity| !self.workspace_requests.accepts(identity))
                    {
                        return;
                    }
                    segmentation
                        .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
                    self.set_ui_status(if deleted_active {
                        "SAM work area deleted; draw or select another area".into()
                    } else {
                        format!("Deleted SAM work area ‘{}’", area.name)
                    });
                }
                Err(message) => {
                    if request_identity
                        .as_ref()
                        .is_none_or(|identity| !self.workspace_requests.accepts(identity))
                    {
                        return;
                    }
                    segmentation
                        .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreaUpserted(
                        area.clone(),
                    ));
                    if deleted_active
                        && self
                            .resources
                            .segmentation()
                            .work_area()
                            .get_untracked()
                            .is_none()
                    {
                        self.select_sam_work_area(Some(area.id.clone()));
                        annotations.dispatch(AnnotationCommand::SelectTool(previous_tool));
                    }
                    self.fail(format!("Could not delete SAM work area: {message}"));
                }
            }
        });
    }

    pub(in crate::app) fn queue_sam_work_area_save(self) {
        if self
            .resources
            .segmentation()
            .work_area()
            .get_untracked()
            .is_none()
        {
            return;
        }
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::AreaSaveDirtyChanged(
                true,
            ),
        );
        if self
            .resources
            .segmentation()
            .area_save_inflight()
            .get_untracked()
        {
            return;
        }
        self.save_sam_work_area();
    }

    pub(in crate::app) fn set_sam_annotation_type(self, class_id: u32) {
        if self
            .resources
            .segmentation()
            .label_schema()
            .get_untracked()
            .classes
            .iter()
            .any(|class| class.class_id == class_id && !class.disabled)
        {
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::ActiveClassChanged(
                    class_id,
                ),
            );
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None),
            );
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::CorrectionsLoaded(
                    Vec::new(),
                ),
            );
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::CorrectionRedoLoaded(
                    Vec::new(),
                ),
            );
            self.queue_sam_work_area_save();
        }
    }

    pub(in crate::app) fn new_sam_annotation_type(self) {
        let Some(name) = window()
            .prompt_with_message("Name the new annotation type")
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let mut schema = self.resources.segmentation().label_schema().get_untracked();
        if schema
            .classes
            .iter()
            .any(|class| class.name.eq_ignore_ascii_case(&name))
        {
            self.shell
                .status(format!("Annotation type ‘{name}’ already exists"));
            return;
        }
        let class_id = schema
            .classes
            .iter()
            .map(|class| class.class_id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
            .max(1);
        let palette = [
            [55, 196, 255, 255],
            [255, 111, 97, 255],
            [126, 211, 33, 255],
            [190, 120, 255, 255],
            [255, 193, 7, 255],
        ];
        schema.classes.push(AnnotationClassDefinition {
            class_id,
            name: name.clone(),
            color_rgba: palette[(class_id as usize - 1) % palette.len()],
            parent_class_id: None,
            description: None,
            ontology_term: None,
            disabled: false,
        });
        schema.revision_id = format!("user-{}", js_sys::Date::now() as u64);
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::LabelSchemaChanged(
                schema,
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::ActiveClassChanged(
                class_id,
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::CorrectionsLoaded(
                Vec::new(),
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::CorrectionRedoLoaded(
                Vec::new(),
            ),
        );
        self.queue_sam_work_area_save();
        self.shell
            .status(format!("Annotation type ‘{name}’ selected"));
    }

    pub(in crate::app) fn rename_sam_annotation_type(self) {
        let class_id = self
            .resources
            .segmentation()
            .active_class_id()
            .get_untracked();
        let current = self
            .resources
            .segmentation()
            .label_schema()
            .get_untracked()
            .classes
            .iter()
            .find(|class| class.class_id == class_id)
            .map(|class| class.name.clone())
            .unwrap_or_default();
        let Some(name) = window()
            .prompt_with_message_and_default("Rename this annotation type", &current)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let mut schema = self.resources.segmentation().label_schema().get_untracked();
        if schema
            .classes
            .iter()
            .any(|class| class.class_id != class_id && class.name.eq_ignore_ascii_case(&name))
        {
            self.shell
                .status(format!("Annotation type ‘{name}’ already exists"));
            return;
        }
        if let Some(class) = schema
            .classes
            .iter_mut()
            .find(|class| class.class_id == class_id)
        {
            class.name = name.clone();
            schema.revision_id = format!("user-{}", js_sys::Date::now() as u64);
            self.resources.segmentation().apply(
                crate::app::services::segmentation_store::SegmentationCommand::LabelSchemaChanged(
                    schema,
                ),
            );
            self.queue_sam_work_area_save();
            self.shell
                .status(format!("Annotation type renamed to ‘{name}’"));
        }
    }

    pub(in crate::app) fn save_sam_work_area(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let (Some(dataset), Some(area)) = (
            self.identity.dataset().get_untracked(),
            segmentation.work_area().get_untracked(),
        ) else {
            return;
        };
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::AreaSaveDirtyChanged(
                false,
            ),
        );
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::AreaSaveInflightChanged(
                true,
            ),
        );
        let id = area.id.clone();
        let request = SamWorkAreaUpdate {
            expected_revision: area.revision,
            name: area.name,
            image_recipe: self.sam_image_recipe(),
            prompts: segmentation.prompts().get_untracked(),
            model_revision_id: segmentation.model_revision_id().get_untracked(),
            label_schema: Some(segmentation.label_schema().get_untracked()),
            active_class_id: Some(segmentation.active_class_id().get_untracked()),
        };
        let origin = self.identity.origin().get_untracked();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamWorkAreaEdit,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: dataset.clone(),
                    id: id.clone(),
                },
                &empty,
            );
            let saved_ok = match match target {
                Ok(target) => patch_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(mut saved) => {
                    if !self.workspace_requests.accepts(&identity) {
                        return;
                    }
                    segmentation
                        .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
                    let current_prompts = segmentation.prompts().get_untracked();
                    if current_prompts.revision != saved.prompts.revision {
                        saved.prompts = current_prompts;
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreaUpserted(
                        saved.clone(),
                    ));
                    if segmentation
                        .work_area()
                        .get_untracked()
                        .as_ref()
                        .is_some_and(|area| area.id == id)
                    {
                        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreaActivated(
                            Some(saved),
                        ));
                    }
                    true
                }
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(message.to_string());
                    false
                }
                Err(_) => return,
            };
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::AreaSaveInflightChanged(
                false,
            ));
            if segmentation.area_save_dirty().get_untracked() {
                self.save_sam_work_area();
            } else if segmentation.preview_after_save() {
                segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewAfterSaveChanged(
                    false,
                ));
                segmentation.apply(
                    crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(
                        false,
                    ),
                );
                if saved_ok {
                    self.request_sam_preview();
                }
            } else if saved_ok {
                self.set_ui_status("SAM prompts saved; press Preview");
            }
        });
    }
}
