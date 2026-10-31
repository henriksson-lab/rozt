// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn create_sam_training_snapshot(self) {
        let Some(dataset) = self.dataset.get_untracked() else {
            return;
        };
        let schema = self.segmentation.label_schema.get_untracked();
        let mut latest = HashMap::new();
        for area in self.segmentation.work_areas.get_untracked() {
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
        let origin = self.origin.get_untracked();
        self.status.set("Creating immutable training set…".into());
        spawn_local(async move {
            match post_json::<newvolim_protocol::AnnotationSnapshot, _>(
                &annotation_snapshots_url(&origin, &dataset),
                &request,
            )
            .await
            {
                Ok(snapshot) => {
                    self.status.set(format!(
                        "Training set ‘{}’ created with {} labels",
                        snapshot.name,
                        snapshot.samples.len()
                    ));
                    self.refresh_annotation_snapshots(dataset);
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn select_sam_work_area(self, id: Option<String>) {
        let selected = id.and_then(|id| {
            self.segmentation
                .work_areas
                .get_untracked()
                .into_iter()
                .find(|area| area.id == id)
        });
        self.segmentation.work_area.set(selected.clone());
        self.segmentation.preview.set(None);
        self.segmentation.corrections.set(Vec::new());
        self.segmentation.correction_redo.set(Vec::new());
        self.segmentation.prompt_undo.set(Vec::new());
        self.segmentation.prompt_redo.set(Vec::new());
        self.segmentation.mask_tiles.set_value(HashMap::new());
        if let Some(area) = selected {
            self.segmentation
                .model_revision_id
                .set(area.model_revision_id.clone());
            if let (Some(schema), Some(class_id)) =
                (area.label_schema.clone(), area.active_class_id)
            {
                self.segmentation.label_schema.set(schema);
                self.segmentation.active_class_id.set(class_id);
            }
            self.segmentation.prompts.set(area.prompts.clone());
            self.segmentation.mask_session.set(Some(area.mask.clone()));
            self.workspace.timepoint.set(area.timepoint);
            let mut focus = self.workspace.focus.get_untracked();
            focus[area.plane.axes().2] = f64::from(area.z);
            self.set_focus(focus);
            self.annotations.tool.set(AnnotationTool::SamPositive);
            self.status.set(format!("SAM work area: {}", area.name));
            if area.preview.is_some() {
                let origin = self.origin.get_untracked();
                let dataset = self.dataset.get_untracked().unwrap_or_default();
                let id = area.id;
                spawn_local(async move {
                    if let Ok(bytes) =
                        get_bytes(&sam_work_area_preview_url(&origin, &dataset, &id)).await
                    {
                        if let Ok(preview) = decode_sam_preview_binary(&bytes) {
                            if self
                                .segmentation
                                .work_area
                                .get_untracked()
                                .as_ref()
                                .is_some_and(|area| area.id == id)
                            {
                                self.segmentation.candidate.set(preview.selected_candidate);
                                self.segmentation.preview.set(Some(preview));
                            }
                        }
                    }
                });
            }
        } else {
            self.segmentation.mask_session.set(None);
            self.segmentation.prompts.set(SamPromptSet {
                revision: 0,
                z: self.workspace.crosshair.get_untracked()[2],
                points: Vec::new(),
                boxes: Vec::new(),
                mask_strokes: Vec::new(),
                mask_session: None,
            });
        }
    }

    pub(super) fn create_sam_work_area(self, plane: Plane, points: [[f64; 2]; 2]) {
        let (Some(dataset), Some(shape)) = (
            self.dataset.get_untracked(),
            self.workspace.voxel_shape.get_untracked(),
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
            self.segmentation.work_areas.get_untracked().len() + 1
        );
        let name = window()
            .prompt_with_message_and_default("Name this SAM work area", &suggested)
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let Some(name) = name else {
            self.annotations.draft.set(Vec::new());
            return;
        };
        let request = SamWorkAreaCreate {
            name,
            timepoint: self.workspace.timepoint.get_untracked(),
            plane,
            z: self.workspace.crosshair.get_untracked()[cut_axis],
            bounds,
            image_recipe: self.sam_image_recipe(),
            model_revision_id: self.segmentation.model_revision_id.get_untracked(),
            label_schema: Some(self.segmentation.label_schema.get_untracked()),
            active_class_id: Some(self.segmentation.active_class_id.get_untracked()),
        };
        let origin = self.origin.get_untracked();
        self.segmentation.inference.set(true);
        self.status.set("Creating SAM work area…".into());
        spawn_local(async move {
            match post_json::<SamWorkArea, _>(&sam_work_areas_url(&origin, &dataset), &request)
                .await
            {
                Ok(area) => {
                    self.segmentation.inference.set(false);
                    self.annotations.draft.set(Vec::new());
                    self.segmentation
                        .work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    self.segmentation
                        .work_areas
                        .update(|areas| areas.push(area.clone()));
                    self.select_sam_work_area(Some(area.id));
                }
                Err(message) => {
                    self.segmentation.inference.set(false);
                    self.annotations.draft.set(Vec::new());
                    self.fail(message);
                }
            }
        });
    }

    pub(super) fn delete_sam_work_area_by_id(self, id: String) {
        let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            self.segmentation
                .work_areas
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
            .segmentation
            .work_area
            .get_untracked()
            .is_some_and(|selected| selected.id == area.id);
        let previous_tool = self.annotations.tool.get_untracked();
        self.segmentation
            .work_areas_generation
            .update_value(|generation| *generation = generation.wrapping_add(1));
        self.segmentation
            .work_areas
            .update(|areas| areas.retain(|item| item.id != area.id));
        if deleted_active {
            self.select_sam_work_area(None);
            self.annotations.tool.set(AnnotationTool::SamArea);
        }
        self.status
            .set(format!("Deleting SAM work area ‘{}’…", area.name));
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match delete_request(&sam_work_area_url(&origin, &dataset, &area.id)).await {
                Ok(()) => {
                    self.segmentation
                        .work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    self.status.set(if deleted_active {
                        "SAM work area deleted; draw or select another area".into()
                    } else {
                        format!("Deleted SAM work area ‘{}’", area.name)
                    });
                }
                Err(message) => {
                    self.segmentation
                        .work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    self.segmentation.work_areas.update(|areas| {
                        if !areas.iter().any(|item| item.id == area.id) {
                            areas.push(area.clone());
                            areas.sort_by(|left, right| {
                                left.name.cmp(&right.name).then(left.id.cmp(&right.id))
                            });
                        }
                    });
                    if deleted_active && self.segmentation.work_area.get_untracked().is_none() {
                        self.select_sam_work_area(Some(area.id.clone()));
                        self.annotations.tool.set(previous_tool);
                    }
                    self.fail(format!("Could not delete SAM work area: {message}"));
                }
            }
        });
    }

    pub(super) fn queue_sam_work_area_save(self) {
        if self.segmentation.work_area.get_untracked().is_none() {
            return;
        }
        self.segmentation.area_save_dirty.set(true);
        if self.segmentation.area_save_inflight.get_untracked() {
            return;
        }
        self.save_sam_work_area();
    }

    pub(super) fn set_sam_annotation_type(self, class_id: u32) {
        if self
            .segmentation
            .label_schema
            .get_untracked()
            .classes
            .iter()
            .any(|class| class.class_id == class_id && !class.disabled)
        {
            self.segmentation.active_class_id.set(class_id);
            self.segmentation.preview.set(None);
            self.segmentation.corrections.set(Vec::new());
            self.segmentation.correction_redo.set(Vec::new());
            self.queue_sam_work_area_save();
        }
    }

    pub(super) fn new_sam_annotation_type(self) {
        let Some(name) = window()
            .prompt_with_message("Name the new annotation type")
            .ok()
            .flatten()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let mut schema = self.segmentation.label_schema.get_untracked();
        if schema
            .classes
            .iter()
            .any(|class| class.name.eq_ignore_ascii_case(&name))
        {
            self.status
                .set(format!("Annotation type ‘{name}’ already exists"));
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
        self.segmentation.label_schema.set(schema);
        self.segmentation.active_class_id.set(class_id);
        self.segmentation.preview.set(None);
        self.segmentation.corrections.set(Vec::new());
        self.segmentation.correction_redo.set(Vec::new());
        self.queue_sam_work_area_save();
        self.status
            .set(format!("Annotation type ‘{name}’ selected"));
    }

    pub(super) fn rename_sam_annotation_type(self) {
        let class_id = self.segmentation.active_class_id.get_untracked();
        let current = self
            .segmentation
            .label_schema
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
        let mut schema = self.segmentation.label_schema.get_untracked();
        if schema
            .classes
            .iter()
            .any(|class| class.class_id != class_id && class.name.eq_ignore_ascii_case(&name))
        {
            self.status
                .set(format!("Annotation type ‘{name}’ already exists"));
            return;
        }
        if let Some(class) = schema
            .classes
            .iter_mut()
            .find(|class| class.class_id == class_id)
        {
            class.name = name.clone();
            schema.revision_id = format!("user-{}", js_sys::Date::now() as u64);
            self.segmentation.label_schema.set(schema);
            self.queue_sam_work_area_save();
            self.status
                .set(format!("Annotation type renamed to ‘{name}’"));
        }
    }

    pub(super) fn save_sam_work_area(self) {
        let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            self.segmentation.work_area.get_untracked(),
        ) else {
            return;
        };
        self.segmentation.area_save_dirty.set(false);
        self.segmentation.area_save_inflight.set(true);
        let id = area.id.clone();
        let request = SamWorkAreaUpdate {
            expected_revision: area.revision,
            name: area.name,
            image_recipe: self.sam_image_recipe(),
            prompts: self.segmentation.prompts.get_untracked(),
            model_revision_id: self.segmentation.model_revision_id.get_untracked(),
            label_schema: Some(self.segmentation.label_schema.get_untracked()),
            active_class_id: Some(self.segmentation.active_class_id.get_untracked()),
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let saved_ok = match patch_json::<SamWorkArea, _>(
                &sam_work_area_url(&origin, &dataset, &id),
                &request,
            )
            .await
            {
                Ok(mut saved) => {
                    self.segmentation
                        .work_areas_generation
                        .update_value(|generation| *generation = generation.wrapping_add(1));
                    let current_prompts = self.segmentation.prompts.get_untracked();
                    if current_prompts.revision != saved.prompts.revision {
                        saved.prompts = current_prompts;
                    }
                    self.segmentation.work_areas.update(|areas| {
                        if let Some(item) = areas.iter_mut().find(|item| item.id == id) {
                            *item = saved.clone();
                        }
                    });
                    if self
                        .segmentation
                        .work_area
                        .get_untracked()
                        .as_ref()
                        .is_some_and(|area| area.id == id)
                    {
                        self.segmentation.work_area.set(Some(saved));
                    }
                    true
                }
                Err(message) => {
                    self.fail(message);
                    false
                }
            };
            self.segmentation.area_save_inflight.set(false);
            if self.segmentation.area_save_dirty.get_untracked() {
                self.save_sam_work_area();
            } else if self.segmentation.preview_after_save.get_value() {
                self.segmentation.preview_after_save.set_value(false);
                self.segmentation.inference.set(false);
                if saved_ok {
                    self.request_sam_preview();
                }
            } else if saved_ok {
                self.status.set("SAM prompts saved; press Preview".into());
            }
        });
    }
}
