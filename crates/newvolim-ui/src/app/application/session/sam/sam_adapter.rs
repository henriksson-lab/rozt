use super::{
    assign_distinct_colors, decode_sam_preview_binary, delete_route, get_route, get_route_bytes,
    patch_route_binary, post_route, post_route_bytes, sam_prompts_can_preview, spawn_local,
    AnnotationCommand, Axis3, HashMap, PanePreset, PerPlane, Plane, SamAcceptMode,
    SamAcceptRequest, SamMaskMode, SamMaskShape, SamMaskStroke, SamPreviewRequest,
    SamPropagationCommitRequest, SamPropagationCorrection, SamPropagationRequest,
    SamWorkAreaChannel, SamWorkAreaImageRecipe, Session,
};
use crate::app::services::feature_store::FeatureCommand;
use crate::dataset_workspace::DatasetCommand;
use leptos::prelude::*;

impl Session {
    pub(in crate::app) fn edit_sam_prompts(self, edit: crate::segmentation_state::PromptEdit) {
        self.clear_ui_error();
        // `SamPromptSet::z` is the index along the work area's cut axis. The name is retained
        // for wire compatibility, but XZ cuts on Y and YZ cuts on X. Using XYZ axis 2 here made
        // every side-plane edit fail durable work-area validation and left Preview racing stale
        // prompts/model state.
        let z = self
            .resources
            .segmentation()
            .work_area()
            .get_untracked()
            .map(|area| area.z)
            .unwrap_or_else(|| {
                self.resources.workspace().crosshair.get_untracked()[Axis3::Z.index()]
            });
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PromptEdited { z, edit },
        );
        self.queue_sam_work_area_save();
        self.set_ui_status("SAM prompts changed; saving…");
    }

    pub(in crate::app) fn undo_sam_prompt(self) {
        if !self
            .resources
            .segmentation()
            .prompt_undo()
            .get_untracked()
            .is_empty()
        {
            self.resources
                .segmentation()
                .apply(crate::app::services::segmentation_store::SegmentationCommand::PromptUndo);
            self.queue_sam_work_area_save();
            self.set_ui_status("SAM prompts changed; press Preview");
        }
    }

    pub(in crate::app) fn redo_sam_prompt(self) {
        if !self
            .resources
            .segmentation()
            .prompt_redo()
            .get_untracked()
            .is_empty()
        {
            self.resources
                .segmentation()
                .apply(crate::app::services::segmentation_store::SegmentationCommand::PromptRedo);
            self.queue_sam_work_area_save();
            self.set_ui_status("SAM prompts changed; press Preview");
        }
    }

    pub(in crate::app) fn clear_sam_prompts(self) {
        let Some(request_identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        if let (Some(dataset), Some(area)) = (
            self.identity.dataset().get_untracked(),
            segmentation.work_area().get_untracked(),
        ) {
            let origin = self.identity.origin().get_untracked();
            let annotations = self.resources.annotations();
            spawn_local(async move {
                let empty = newvolim_protocol::NoParameters {};
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SamWorkAreaClear,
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
                    Ok(cleared) => {
                        if !self.workspace_requests.accepts(&request_identity) {
                            return;
                        }
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationAdvanced);
                        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PromptsRestored(
                            cleared.prompts.clone(),
                        ));
                        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(
                            Some(cleared.mask.clone()),
                        ));
                        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                            HashMap::new(),
                        ));
                        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None));
                        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreaActivated(
                            Some(cleared.clone()),
                        ));
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreaUpserted(cleared));
                        annotations.dispatch(AnnotationCommand::ClearDraft);
                        self.set_ui_status("SAM work area cleared");
                    }
                    Err(message) if self.workspace_requests.accepts(&request_identity) => {
                        self.fail(message.to_string())
                    }
                    Err(_) => {}
                }
            });
            return;
        }
        self.discard_sam_mask_session();
        self.edit_sam_prompts(crate::segmentation_state::PromptEdit::Clear);
        self.resources
            .annotations()
            .dispatch(AnnotationCommand::ClearDraft);
    }

    pub(in crate::app) fn delete_sam_point(self, index: usize) {
        if index
            >= self
                .resources
                .segmentation()
                .prompts()
                .get_untracked()
                .points
                .len()
        {
            return;
        }
        self.edit_sam_prompts(crate::segmentation_state::PromptEdit::DeletePoint(index));
        self.set_ui_status("SAM point deleted; press Preview");
    }

    pub(in crate::app) fn discard_sam_mask_session(self) {
        let session = self.resources.segmentation().mask_session().get_untracked();
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::MaskSessionChanged(None),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::MaskTilesLoaded(
                HashMap::new(),
            ),
        );
        let (Some(session), Some(dataset)) = (session, self.identity.dataset().get_untracked())
        else {
            return;
        };
        let origin = self.identity.origin().get_untracked();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            if let Ok(target) = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamMaskSessionDelete,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset,
                    id: session.id,
                },
                &empty,
            ) {
                let _ = delete_route(&target).await;
            }
        });
    }

    pub(in crate::app) fn finish_sam_polygon(self) {
        let points = self.resources.annotations().draft.get_untracked();
        self.resources
            .annotations()
            .dispatch(AnnotationCommand::ClearDraft);
        if points.len() < 3 {
            return;
        }
        self.edit_sam_prompts(crate::segmentation_state::PromptEdit::AddMaskStroke(
            SamMaskStroke {
                mode: SamMaskMode::Add,
                shape: SamMaskShape::Polygon,
                radius_level_zero: 0.0,
                points,
            },
        ));
    }

    pub(in crate::app) fn request_sam_preview(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let (Some(dataset), origin) = (
            self.identity.dataset().get_untracked(),
            self.identity.origin().get_untracked(),
        ) else {
            return;
        };
        let Some(area) = segmentation.work_area().get_untracked() else {
            self.fail("Draw or select a SAM work area before Preview");
            return;
        };
        let prompts = segmentation.prompts().get_untracked();
        let local_state_not_acknowledged = area.prompts != prompts
            || area.model_revision_id != segmentation.model_revision_id().get_untracked();
        if segmentation.area_save_inflight().get_untracked()
            || segmentation.area_save_dirty().get_untracked()
            || local_state_not_acknowledged
        {
            segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewAfterSaveChanged(
                true,
            ));
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(
                    true,
                ),
            );
            self.shell
                .status("Saving SAM prompts, then updating the preview…");
            if !segmentation.area_save_inflight().get_untracked() {
                segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::AreaSaveDirtyChanged(true));
                self.save_sam_work_area();
            }
            return;
        }
        if !sam_prompts_can_preview(&prompts)
            && !self
                .resources
                .segmentation()
                .mask_session()
                .get_untracked()
                .is_some_and(|session| session.tile_count > 0)
        {
            self.fail("Place a positive point, box, or label before Preview");
            return;
        }
        let revision = prompts.revision;
        let image_recipe_revision = self
            .resources
            .segmentation()
            .work_area()
            .get_untracked()
            .map(|area| area.image_recipe.revision)
            .unwrap_or_else(|| self.resources.runtime().tile_generation().get_untracked());
        self.clear_ui_error();
        let plane = area.plane;
        let model_revision_id = segmentation.model_revision_id().get_untracked();
        let work_area_id = Some(area.id.clone());
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(true),
        );
        self.set_ui_status("Updating SAM preview…");
        spawn_local(async move {
            let prompts = match self
                .sam_wire_prompts(&identity, segmentation, &origin, &dataset, prompts)
                .await
            {
                Ok(prompts) => prompts,
                Err(message) => {
                    if self.workspace_requests.accepts(&identity)
                        && revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                        self.fail(message.to_string());
                    }
                    return;
                }
            };
            let request = SamPreviewRequest {
                prompts,
                plane,
                image_recipe_revision,
                model_revision_id,
                work_area_id,
            };
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamPreview,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            let preview = match target {
                Ok(target) => post_route_bytes(&target, &request).await,
                Err(error) => Err(error.into()),
            }
            .and_then(|bytes| decode_sam_preview_binary(&bytes).map_err(Into::into));
            match preview {
                Ok(response)
                    if self.workspace_requests.accepts(&identity)
                        && response.prompt_revision
                            == segmentation.prompts().get_untracked().revision =>
                {
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::CandidateSelected(
                        response.selected_candidate,
                    ));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(Some(
                        response,
                    )));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    self.set_ui_status("SAM preview ready");
                    self.refresh_sam_work_areas();
                }
                Ok(_) => {
                    if self.workspace_requests.accepts(&identity)
                        && revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    }
                }
                Err(message) => {
                    if self.workspace_requests.accepts(&identity)
                        && revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                        self.fail(message.to_string());
                    }
                }
            }
        });
    }

    pub(in crate::app) fn start_sam_propagation(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let workspace = self.resources.workspace();
        let prompts = segmentation.prompts().get_untracked();
        let request = SamPropagationRequest {
            prompts,
            image_recipe_revision: self.resources.runtime().tile_generation().get_untracked(),
            z_start: segmentation.z_start().get_untracked(),
            z_end: segmentation.z_end().get_untracked(),
            direction: segmentation.direction().get_untracked(),
            object_id: 1,
        };
        let generation = self
            .resources
            .segmentation()
            .propagation_generation()
            .wrapping_add(1);
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PropagationGenerationSet(
                generation,
            ),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(true),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PropagationPreviewSelected(None),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PropagationMasksLoaded(
                Vec::new(),
            ),
        );
        self.set_ui_status("Preparing SAM z propagation…");
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let start_target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamPropagationStart,
            >(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: identity.route_name.clone(),
                },
                &empty,
            );
            let started = match start_target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            };
            let mut status = match started {
                Ok(status) => status,
                Err(message) => {
                    if self.workspace_requests.accepts(&identity) {
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                        self.fail(message.to_string());
                    }
                    return;
                }
            };
            if !self.workspace_requests.accepts(&identity) {
                return;
            }
            let id = status.id.clone();
            segmentation.apply(
                crate::app::services::segmentation_store::SegmentationCommand::PropagationChanged(
                    Some(status.clone()),
                ),
            );
            loop {
                if !self.workspace_requests.accepts(&identity)
                    || segmentation.propagation_generation() != generation
                {
                    return;
                }
                let current_z = workspace.crosshair.get_untracked()[2];
                let loaded = segmentation.propagation_masks().get_untracked();
                let next_z = status
                    .available_z
                    .iter()
                    .copied()
                    .find(|z| {
                        *z == current_z
                            && !loaded.iter().any(|(revision, loaded, _)| {
                                *revision == status.revision && loaded == z
                            })
                    })
                    .or_else(|| {
                        status.available_z.iter().copied().find(|z| {
                            !loaded.iter().any(|(revision, loaded, _)| {
                                *revision == status.revision && loaded == z
                            })
                        })
                    });
                if let Some(z) = next_z {
                    let slice_target = crate::transport::core::route_target::<
                        newvolim_api_contracts::endpoints::SamPropagationSlice,
                    >(
                        &identity.origin,
                        &newvolim_api_contracts::endpoints::DatasetPropagationSlicePath {
                            dataset: identity.route_name.clone(),
                            id: id.clone(),
                            z,
                        },
                        &empty,
                    );
                    let preview = match slice_target {
                        Ok(target) => get_route_bytes(&target).await,
                        Err(error) => Err(error.into()),
                    }
                    .and_then(|bytes| decode_sam_preview_binary(&bytes).map_err(Into::into));
                    if !self.workspace_requests.accepts(&identity)
                        || segmentation.propagation_generation() != generation
                    {
                        return;
                    }
                    match preview {
                        Ok(preview) => {
                            if let Some(mask) = preview
                                .candidates
                                .iter()
                                .find(|candidate| candidate.candidate == preview.selected_candidate)
                                .and_then(|candidate| candidate.mask.clone())
                            {
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PropagationMaskRecorded((
                                        status.revision,
                                        z,
                                        mask,
                                    )),
                                );
                            }
                            if z == current_z {
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::CandidateSelected(
                                        preview.selected_candidate,
                                    ),
                                );
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(Some(preview)),
                                );
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PropagationPreviewSelected(
                                        Some(z),
                                    ),
                                );
                            }
                        }
                        Err(message) => self.set_ui_status(message.to_string()),
                    }
                }
                segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationChanged(Some(
                    status.clone(),
                )));
                self.set_ui_status(format!(
                    "SAM z propagation: {}/{} slices ({:?})",
                    status.completed, status.total, status.state
                ));
                let all_previews_loaded =
                    status.available_z.iter().all(|z| {
                        segmentation.propagation_masks().get_untracked().iter().any(
                            |(revision, loaded, _)| *revision == status.revision && loaded == z,
                        )
                    });
                if status.state.terminal() && all_previews_loaded {
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    if let Some(message) = status.error.clone() {
                        self.fail(message.to_string());
                    }
                    return;
                }
                gloo_timers::future::TimeoutFuture::new(if status.state.terminal() {
                    0
                } else {
                    250
                })
                .await;
                let status_target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SamPropagationStatus,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset: identity.route_name.clone(),
                        id: id.clone(),
                    },
                    &empty,
                );
                match match status_target {
                    Ok(target) => get_route(&target).await,
                    Err(error) => Err(error.into()),
                } {
                    Ok(next) if self.workspace_requests.accepts(&identity) => status = next,
                    Ok(_) => return,
                    Err(message) => {
                        if self.workspace_requests.accepts(&identity) {
                            segmentation
                                .apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                            self.fail(message.to_string());
                        }
                        return;
                    }
                }
            }
        });
    }

    pub(in crate::app) fn correct_sam_propagation(self) {
        let (Some(identity), Some(current)) = (
            self.workspace_requests.identity(),
            self.resources.segmentation().propagation().get_untracked(),
        ) else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let workspace = self.resources.workspace();
        let correction = SamPropagationCorrection {
            expected_revision: current.revision,
            prompts: self.resources.segmentation().prompts().get_untracked(),
            direction: self.resources.segmentation().direction().get_untracked(),
        };
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(true),
        );
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PropagationPreviewSelected(None),
        );
        let generation = self
            .resources
            .segmentation()
            .propagation_generation()
            .wrapping_add(1);
        self.resources.segmentation().apply(
            crate::app::services::segmentation_store::SegmentationCommand::PropagationGenerationSet(
                generation,
            ),
        );
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamPropagationCorrect,
            >(
                &identity.origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: identity.route_name.clone(),
                    id: current.id.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &correction).await,
                Err(error) => Err(error.into()),
            } {
                Ok(status) if self.workspace_requests.accepts(&identity) => {
                    // Keep the previous volume preview visible and replace its slices as the
                    // corrected revision arrives. The current slice is fetched first.
                    let current_z = workspace.crosshair.get_untracked()[2];
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationChanged(Some(
                        status.clone(),
                    )));
                    let mut slices = status.available_z.clone();
                    slices.sort_unstable_by_key(|z| (*z != current_z, *z));
                    for z in slices {
                        if !self.workspace_requests.accepts(&identity)
                            || segmentation.propagation_generation() != generation
                        {
                            return;
                        }
                        let slice_target = crate::transport::core::route_target::<
                            newvolim_api_contracts::endpoints::SamPropagationSlice,
                        >(
                            &identity.origin,
                            &newvolim_api_contracts::endpoints::DatasetPropagationSlicePath {
                                dataset: identity.route_name.clone(),
                                id: current.id.clone(),
                                z,
                            },
                            &empty,
                        );
                        let preview = match slice_target {
                            Ok(target) => get_route_bytes(&target).await,
                            Err(error) => Err(error.into()),
                        }
                        .and_then(|bytes| decode_sam_preview_binary(&bytes).map_err(Into::into));
                        if !self.workspace_requests.accepts(&identity)
                            || segmentation.propagation_generation() != generation
                        {
                            return;
                        }
                        if let Ok(preview) = preview {
                            if let Some(mask) = preview
                                .candidates
                                .iter()
                                .find(|candidate| candidate.candidate == preview.selected_candidate)
                                .and_then(|candidate| candidate.mask.clone())
                            {
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PropagationMaskRecorded((
                                        status.revision,
                                        z,
                                        mask,
                                    )),
                                );
                            }
                            if z == current_z {
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(Some(preview)),
                                );
                                segmentation.apply(
                                    crate::app::services::segmentation_store::SegmentationCommand::PropagationPreviewSelected(
                                        Some(z),
                                    ),
                                );
                            }
                        }
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    self.set_ui_status("SAM z correction ready");
                }
                Ok(_) => {}
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    self.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn cancel_sam_propagation(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let (Some(dataset), Some(current)) = (
            self.identity.dataset().get_untracked(),
            segmentation.propagation().get_untracked(),
        ) else {
            return;
        };
        let origin = self.identity.origin().get_untracked();
        segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationGenerationAdvanced);
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamPropagationCancel,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: dataset.clone(),
                    id: current.id.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => delete_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(status) => {
                    if !self.workspace_requests.accepts(&identity) {
                        return;
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationChanged(Some(
                        status,
                    )));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationMasksLoaded(
                        Vec::new(),
                    ));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    self.set_ui_status("SAM z propagation cancelled");
                }
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn commit_sam_propagation(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let (Some(dataset), Some(current)) = (
            self.identity.dataset().get_untracked(),
            segmentation.propagation().get_untracked(),
        ) else {
            return;
        };
        let origin = self.identity.origin().get_untracked();
        let request = SamPropagationCommitRequest {
            expected_revision: current.revision,
            result_name: segmentation.result_name().get_untracked(),
            label_id: segmentation.label_id().get_untracked(),
        };
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(true),
        );
        self.set_ui_status("Publishing propagated SAM volume…");
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamPropagationCommit,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetItemPath {
                    dataset: dataset.clone(),
                    id: current.id.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => post_route(&target, &request).await,
                Err(error) => Err(error.into()),
            } {
                Ok(result) => {
                    if !self.workspace_requests.accepts(&identity) {
                        return;
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationChanged(None));
                    segmentation.apply(
                        crate::app::services::segmentation_store::SegmentationCommand::PropagationPreviewSelected(None),
                    );
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PropagationMasksLoaded(
                        Vec::new(),
                    ));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None));
                    self.clear_sam_prompts();
                    self.set_ui_status(format!(
                        "Published {} as a 3D object ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    self.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn accept_sam_preview(self) {
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let (Some(dataset), Some(preview)) = (
            self.identity.dataset().get_untracked(),
            segmentation.preview().get_untracked(),
        ) else {
            return;
        };
        let origin = self.identity.origin().get_untracked();
        let prompts = segmentation.prompts().get_untracked();
        let prompt_revision = prompts.revision;
        let candidate = segmentation.candidate().get_untracked();
        let result_name = segmentation.result_name().get_untracked();
        let mode = segmentation.accept_mode().get_untracked();
        let label_id =
            (mode != SamAcceptMode::NewResult).then(|| segmentation.label_id().get_untracked());
        let schema = segmentation.label_schema().get_untracked();
        let annotation_class = schema
            .classes
            .iter()
            .find(|class| class.class_id == segmentation.active_class_id().get_untracked())
            .cloned();
        let schema_revision_id = annotation_class
            .as_ref()
            .map(|_| schema.revision_id.clone());
        let plane = segmentation
            .work_area()
            .get_untracked()
            .map(|area| area.plane)
            .unwrap_or_default();
        let work_area_id = segmentation.work_area().get_untracked().map(|area| area.id);
        let model_revision_id = segmentation.model_revision_id().get_untracked();
        let corrections = segmentation.corrections().get_untracked();
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(true),
        );
        self.set_ui_status("Publishing SAM label…");
        spawn_local(async move {
            let prompts = match self
                .sam_wire_prompts(&identity, segmentation, &origin, &dataset, prompts)
                .await
            {
                Ok(prompts) => prompts,
                Err(message) => {
                    if self.workspace_requests.accepts(&identity)
                        && prompt_revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                        self.fail(message.to_string());
                    }
                    return;
                }
            };
            let request = SamAcceptRequest {
                preview: SamPreviewRequest {
                    prompts,
                    plane,
                    image_recipe_revision: preview.image_recipe_revision,
                    model_revision_id,
                    work_area_id,
                },
                candidate,
                result_name,
                corrections,
                annotation_class,
                label_schema_revision_id: schema_revision_id,
                mode,
                label_id,
            };
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamAccept,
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
                Ok(result) => {
                    if !self.workspace_requests.accepts(&identity) {
                        return;
                    }
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::PreviewChanged(None));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::CorrectionsLoaded(
                        Vec::new(),
                    ));
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::CorrectionRedoLoaded(
                        Vec::new(),
                    ));
                    self.clear_sam_prompts();
                    self.set_ui_status(format!(
                        "Published {} ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) if self.workspace_requests.accepts(&identity) => {
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::InferenceChanged(false));
                    self.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn sam_image_recipe(self) -> SamWorkAreaImageRecipe {
        let windows = self.resources.workspace().slice_windows.get_untracked();
        SamWorkAreaImageRecipe {
            revision: self.resources.runtime().tile_generation().get_untracked(),
            channels: self
                .resources
                .workspace()
                .layers
                .get_untracked()
                .into_iter()
                .flat_map(|layer| {
                    let visible = layer.visible;
                    let windows = &windows;
                    layer
                        .channels
                        .into_iter()
                        .map(move |channel| SamWorkAreaChannel {
                            layer_id: layer.layer_id,
                            source_index: channel.source_index,
                            enabled: visible && channel.enabled,
                            color_srgb: channel.color_srgb,
                            window: windows
                                .get(&(layer.layer_id, channel.source_index))
                                .copied()
                                .unwrap_or([channel.window_start, channel.window_end]),
                            opacity: channel.opacity,
                            inverted: channel.inverted,
                        })
                })
                .collect(),
        }
    }

    pub(in crate::app) fn refresh_sam_work_areas(self) {
        if !crate::ui_capabilities::compiled(crate::ui_capabilities::UiCapability::Overlay(
            crate::ui_capabilities::OverlayCapability::SamObjects,
        )) {
            return;
        }
        let Some(identity) = self.workspace_requests.identity() else {
            return;
        };
        let segmentation = self.resources.segmentation();
        let (Some(dataset), origin) = (
            self.identity.dataset().get_untracked(),
            self.identity.origin().get_untracked(),
        ) else {
            return;
        };
        let generation = segmentation.work_areas_generation().wrapping_add(1);
        segmentation.apply(
            crate::app::services::segmentation_store::SegmentationCommand::WorkAreasGenerationSet(
                generation,
            ),
        );
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = crate::transport::core::route_target::<
                newvolim_api_contracts::endpoints::SamWorkAreaList,
            >(
                &origin,
                &newvolim_api_contracts::endpoints::DatasetPath {
                    dataset: dataset.clone(),
                },
                &empty,
            );
            match match target {
                Ok(target) => get_route(&target).await,
                Err(error) => Err(error.into()),
            } {
                Ok(areas)
                    if self.workspace_requests.accepts(&identity)
                        && segmentation.work_areas_generation() == generation =>
                {
                    let sole_area = (areas.len() == 1).then(|| areas[0].id.clone());
                    segmentation.apply(crate::app::services::segmentation_store::SegmentationCommand::WorkAreasLoaded(areas));
                    // A persisted work area being visible in the sidebar while every prompt tool
                    // is disabled looks like a broken editor. With no choice to resolve, make the
                    // sole area active immediately. Multiple areas still require an explicit
                    // selection because changing the active plane/focus is consequential.
                    if segmentation.work_area().get_untracked().is_none() {
                        if let Some(id) = sole_area {
                            self.select_sam_work_area(Some(id));
                        }
                    }
                }
                Ok(_) => {}
                Err(message) => self.fail(message.to_string()),
            }
        });
    }
}
