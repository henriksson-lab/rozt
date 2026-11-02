//! SAM prompt and preview operations.
use crate::api::{
    decode_sam_preview_binary, encode_sam_mask_patch, Axis3, PerPlane, SamAcceptMode,
    SamAcceptRequest, SamMaskMode, SamMaskPatch, SamMaskPatchHeader, SamMaskSessionCreate,
    SamMaskSessionRef, SamMaskShape, SamMaskStroke, SamMaskTileDescriptor, SamMaskTilePlanes,
    SamPreviewRequest, SamPromptSet, SamPropagationCommitRequest, SamPropagationCorrection,
    SamPropagationRequest, SamWorkAreaChannel, SamWorkAreaImageRecipe, SAM_MASK_TILE_SIDE,
};
use crate::app::http_client::{
    delete_route, get_route, get_route_bytes, patch_route_binary, post_route, post_route_bytes,
};
use crate::app::{
    api, assign_distinct_colors, rasterize_sam_mask_tiles, sam_prompts_can_preview, spawn_local,
    AnnotationCommand, DatasetCommand, FeatureCommand, HashMap, HashSet, PanePreset, Plane,
    SegmentationDomainStore, Session, WorkspaceRequestIdentity,
};
use leptos::prelude::*;

impl Session {
    pub(in crate::app) fn edit_sam_prompts(self, edit: crate::app::SamPromptEdit) {
        self.error.set(None);
        // `SamPromptSet::z` is the index along the work area's cut axis. The name is retained
        // for wire compatibility, but XZ cuts on Y and YZ cuts on X. Using XYZ axis 2 here made
        // every side-plane edit fail durable work-area validation and left Preview racing stale
        // prompts/model state.
        let z = self
            .segmentation_store()
            .work_area()
            .get_untracked()
            .map(|area| area.z)
            .unwrap_or_else(|| self.workspace_store().crosshair.get_untracked()[Axis3::Z.index()]);
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::PromptEdited { z, edit });
        self.queue_sam_work_area_save();
        self.status.set("SAM prompts changed; saving…".into());
    }

    pub(in crate::app) fn undo_sam_prompt(self) {
        if !self
            .segmentation_store()
            .prompt_undo()
            .get_untracked()
            .is_empty()
        {
            self.segmentation_store()
                .apply(crate::app::SegmentationCommand::PromptUndo);
            self.queue_sam_work_area_save();
            self.status.set("SAM prompts changed; press Preview".into());
        }
    }

    pub(in crate::app) fn redo_sam_prompt(self) {
        if !self
            .segmentation_store()
            .prompt_redo()
            .get_untracked()
            .is_empty()
        {
            self.segmentation_store()
                .apply(crate::app::SegmentationCommand::PromptRedo);
            self.queue_sam_work_area_save();
            self.status.set("SAM prompts changed; press Preview".into());
        }
    }

    pub(in crate::app) fn clear_sam_prompts(self) {
        let Some(request_identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        if let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            segmentation.work_area().get_untracked(),
        ) {
            let origin = self.origin.get_untracked();
            let annotations = self.annotation_store();
            spawn_local(async move {
                let empty = newvolim_protocol::NoParameters {};
                let target =
                    api::route_target::<newvolim_api_contracts::endpoints::LegacySamWorkAreaClear>(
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
                        if !self.accepts_workspace_request(&request_identity) {
                            return;
                        }
                        segmentation
                            .apply(crate::app::SegmentationCommand::WorkAreasGenerationAdvanced);
                        segmentation.apply(crate::app::SegmentationCommand::PromptsRestored(
                            cleared.prompts.clone(),
                        ));
                        segmentation.apply(crate::app::SegmentationCommand::MaskSessionChanged(
                            Some(cleared.mask.clone()),
                        ));
                        segmentation.apply(crate::app::SegmentationCommand::MaskTilesLoaded(
                            HashMap::new(),
                        ));
                        segmentation.apply(crate::app::SegmentationCommand::PreviewChanged(None));
                        segmentation.apply(crate::app::SegmentationCommand::WorkAreaActivated(
                            Some(cleared.clone()),
                        ));
                        segmentation
                            .apply(crate::app::SegmentationCommand::WorkAreaUpserted(cleared));
                        annotations.dispatch(AnnotationCommand::ClearDraft);
                        self.status.set("SAM work area cleared".into());
                    }
                    Err(message) if self.accepts_workspace_request(&request_identity) => {
                        self.fail(message.to_string())
                    }
                    Err(_) => {}
                }
            });
            return;
        }
        self.discard_sam_mask_session();
        self.edit_sam_prompts(crate::app::SamPromptEdit::Clear);
        self.annotation_store()
            .dispatch(AnnotationCommand::ClearDraft);
    }

    pub(in crate::app) fn delete_sam_point(self, index: usize) {
        if index
            >= self
                .segmentation_store()
                .prompts()
                .get_untracked()
                .points
                .len()
        {
            return;
        }
        self.edit_sam_prompts(crate::app::SamPromptEdit::DeletePoint(index));
        self.status.set("SAM point deleted; press Preview".into());
    }

    pub(in crate::app) fn discard_sam_mask_session(self) {
        let session = self.segmentation_store().mask_session().get_untracked();
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::MaskSessionChanged(None));
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::MaskTilesLoaded(
                HashMap::new(),
            ));
        let (Some(session), Some(dataset)) = (session, self.dataset.get_untracked()) else {
            return;
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            if let Ok(target) =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamMaskSessionDelete>(
                    &origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset,
                        id: session.id,
                    },
                    &empty,
                )
            {
                let _ = delete_route(&target).await;
            }
        });
    }

    pub(in crate::app) fn finish_sam_polygon(self) {
        let points = self.annotation_store().draft.get_untracked();
        self.annotation_store()
            .dispatch(AnnotationCommand::ClearDraft);
        if points.len() < 3 {
            return;
        }
        self.edit_sam_prompts(crate::app::SamPromptEdit::AddMaskStroke(SamMaskStroke {
            mode: SamMaskMode::Add,
            shape: SamMaskShape::Polygon,
            radius_level_zero: 0.0,
            points,
        }));
    }

    pub(in crate::app) async fn sam_wire_prompts(
        self,
        identity: &WorkspaceRequestIdentity,
        segmentation: SegmentationDomainStore,
        origin: &str,
        dataset: &str,
        mut prompts: SamPromptSet,
    ) -> Result<SamPromptSet, String> {
        if prompts.mask_strokes.is_empty() {
            if segmentation.work_area().get_untracked().is_some() {
                prompts.mask_session =
                    segmentation
                        .mask_session()
                        .get_untracked()
                        .map(|session| SamMaskSessionRef {
                            id: session.id,
                            revision: session.revision,
                        });
                return Ok(prompts);
            }
            if let Some(session) = segmentation.mask_session().get_untracked() {
                let empty = newvolim_protocol::NoParameters {};
                let target = api::route_target::<
                    newvolim_api_contracts::endpoints::LegacySamMaskSessionDelete,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset: dataset.into(),
                        id: session.id,
                    },
                    &empty,
                )?;
                delete_route(&target)
                    .await
                    .map_err(|error| error.to_string())?;
                if !self.accepts_workspace_request(identity) {
                    return Err("SAM workspace changed while preparing prompts".into());
                }
                segmentation.apply(crate::app::SegmentationCommand::MaskSessionChanged(None));
                segmentation.apply(crate::app::SegmentationCommand::MaskTilesLoaded(
                    HashMap::new(),
                ));
            }
            prompts.mask_session = None;
            return Ok(prompts);
        }

        let shape = self
            .workspace_store()
            .voxel_shape
            .get_untracked()
            .ok_or("image dimensions are unavailable for the SAM mask")?;
        let plane = segmentation
            .work_area()
            .get_untracked()
            .map(|area| area.plane)
            .unwrap_or(Plane::Xy);
        let (h_axis, v_axis, _) = plane.axes();
        let plane_shape = [shape[h_axis], shape[v_axis]];
        let wanted = rasterize_sam_mask_tiles(&prompts.mask_strokes, plane_shape);
        let mut state = segmentation.mask_session().get_untracked();
        if state.as_ref().is_some_and(|session| session.z != prompts.z) {
            if let Some(old) = state.take() {
                let empty = newvolim_protocol::NoParameters {};
                if let Ok(target) = api::route_target::<
                    newvolim_api_contracts::endpoints::LegacySamMaskSessionDelete,
                >(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset: dataset.into(),
                        id: old.id,
                    },
                    &empty,
                ) {
                    let _ = delete_route(&target).await;
                }
            }
            if !self.accepts_workspace_request(identity) {
                return Err("SAM workspace changed while preparing prompts".into());
            }
            segmentation.apply(crate::app::SegmentationCommand::MaskSessionChanged(None));
            segmentation.apply(crate::app::SegmentationCommand::MaskTilesLoaded(
                HashMap::new(),
            ));
        }
        if state.is_none() {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamMaskSessionCreate>(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: dataset.into(),
                    },
                    &empty,
                )?;
            state = Some(
                post_route(&target, &SamMaskSessionCreate { z: prompts.z })
                    .await
                    .map_err(|error| error.to_string())?,
            );
            if !self.accepts_workspace_request(identity) {
                return Err("SAM workspace changed while preparing prompts".into());
            }
            segmentation.apply(crate::app::SegmentationCommand::MaskTilesLoaded(
                HashMap::new(),
            ));
        }
        let mut state = state.expect("SAM mask session was created");
        let previous = segmentation.mask_tiles();
        let mut changed = wanted
            .keys()
            .chain(previous.keys())
            .copied()
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|key| wanted.get(key) != previous.get(key))
            .collect::<Vec<_>>();
        changed.sort_unstable_by_key(|&(x, y)| (y, x));

        for keys in changed.chunks(256) {
            let mut tiles = Vec::with_capacity(keys.len());
            let mut planes = Vec::with_capacity(keys.len());
            for &(tile_x, tile_y) in keys {
                let width = plane_shape[0]
                    .saturating_sub(tile_x.saturating_mul(SAM_MASK_TILE_SIDE))
                    .min(SAM_MASK_TILE_SIDE);
                let height = plane_shape[1]
                    .saturating_sub(tile_y.saturating_mul(SAM_MASK_TILE_SIDE))
                    .min(SAM_MASK_TILE_SIDE);
                if width == 0 || height == 0 {
                    continue;
                }
                let bytes = ((u64::from(width) * u64::from(height) + 7) / 8) as usize;
                tiles.push(SamMaskTileDescriptor {
                    tile_x,
                    tile_y,
                    width,
                    height,
                });
                planes.push(wanted.get(&(tile_x, tile_y)).cloned().unwrap_or_else(|| {
                    SamMaskTilePlanes {
                        foreground: vec![0; bytes],
                        background: vec![0; bytes],
                    }
                }));
            }
            if tiles.is_empty() {
                continue;
            }
            let encoded = encode_sam_mask_patch(&SamMaskPatch {
                header: SamMaskPatchHeader {
                    expected_revision: state.revision,
                    z: prompts.z,
                    tile_size: SAM_MASK_TILE_SIDE,
                    tiles,
                },
                planes,
            })?;
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamMaskSessionEdit>(
                    origin,
                    &newvolim_api_contracts::endpoints::DatasetItemPath {
                        dataset: dataset.into(),
                        id: state.id.clone(),
                    },
                    &empty,
                )?;
            match patch_route_binary(&target, encoded).await {
                Ok(next) if self.accepts_workspace_request(identity) => state = next,
                Ok(_) => return Err("SAM workspace changed while preparing prompts".into()),
                Err(message) => {
                    if segmentation.work_area().get_untracked().is_none() {
                        if let Ok(target) = api::route_target::<
                            newvolim_api_contracts::endpoints::LegacySamMaskSessionDelete,
                        >(
                            origin,
                            &newvolim_api_contracts::endpoints::DatasetItemPath {
                                dataset: dataset.into(),
                                id: state.id.clone(),
                            },
                            &empty,
                        ) {
                            let _ = delete_route(&target).await;
                        }
                        if self.accepts_workspace_request(identity) {
                            segmentation
                                .apply(crate::app::SegmentationCommand::MaskSessionChanged(None));
                            segmentation.apply(crate::app::SegmentationCommand::MaskTilesLoaded(
                                HashMap::new(),
                            ));
                        }
                    }
                    return Err(message.to_string());
                }
            }
        }
        if !self.accepts_workspace_request(identity) {
            return Err("SAM workspace changed while preparing prompts".into());
        }
        segmentation.apply(crate::app::SegmentationCommand::MaskTilesLoaded(wanted));
        segmentation.apply(crate::app::SegmentationCommand::MaskSessionChanged(Some(
            state.clone(),
        )));
        prompts.mask_session = Some(SamMaskSessionRef {
            id: state.id.clone(),
            revision: state.revision,
        });
        segmentation.apply(crate::app::SegmentationCommand::PromptMaskSessionChanged(
            Some(SamMaskSessionRef {
                id: state.id.clone(),
                revision: state.revision,
            }),
        ));
        if let Some(mut area) = segmentation.work_area().get_untracked() {
            segmentation.apply(crate::app::SegmentationCommand::WorkAreasGenerationAdvanced);
            area.mask = state.clone();
            area.prompts.mask_session = segmentation.prompts().get_untracked().mask_session;
            segmentation.apply(crate::app::SegmentationCommand::WorkAreaActivated(Some(
                area.clone(),
            )));
            segmentation.apply(crate::app::SegmentationCommand::WorkAreaUpserted(area));
        }
        prompts.mask_strokes.clear();
        Ok(prompts)
    }

    pub(in crate::app) fn request_sam_preview(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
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
            segmentation.apply(crate::app::SegmentationCommand::PreviewAfterSaveChanged(
                true,
            ));
            segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(true));
            self.status
                .set("Saving SAM prompts, then updating the preview…".into());
            if !segmentation.area_save_inflight().get_untracked() {
                segmentation.apply(crate::app::SegmentationCommand::AreaSaveDirtyChanged(true));
                self.save_sam_work_area();
            }
            return;
        }
        if !sam_prompts_can_preview(&prompts)
            && !self
                .segmentation_store()
                .mask_session()
                .get_untracked()
                .is_some_and(|session| session.tile_count > 0)
        {
            self.fail("Place a positive point, box, or label before Preview");
            return;
        }
        let revision = prompts.revision;
        let image_recipe_revision = self
            .segmentation_store()
            .work_area()
            .get_untracked()
            .map(|area| area.image_recipe.revision)
            .unwrap_or_else(|| self.dataset_runtime().tile_generation().get_untracked());
        self.error.set(None);
        let plane = area.plane;
        let model_revision_id = segmentation.model_revision_id().get_untracked();
        let work_area_id = Some(area.id.clone());
        segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(true));
        self.status.set("Updating SAM preview…".into());
        spawn_local(async move {
            let prompts = match self
                .sam_wire_prompts(&identity, segmentation, &origin, &dataset, prompts)
                .await
            {
                Ok(prompts) => prompts,
                Err(message) => {
                    if self.accepts_workspace_request(&identity)
                        && revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::SegmentationCommand::InferenceChanged(false));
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
            let target = api::route_target::<newvolim_api_contracts::endpoints::LegacySamPreview>(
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
                    if self.accepts_workspace_request(&identity)
                        && response.prompt_revision
                            == segmentation.prompts().get_untracked().revision =>
                {
                    segmentation.apply(crate::app::SegmentationCommand::CandidateSelected(
                        response.selected_candidate,
                    ));
                    segmentation.apply(crate::app::SegmentationCommand::PreviewChanged(Some(
                        response,
                    )));
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    self.status.set("SAM preview ready".into());
                    self.refresh_sam_work_areas();
                }
                Ok(_) => {
                    if self.accepts_workspace_request(&identity)
                        && revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    }
                }
                Err(message) => {
                    if self.accepts_workspace_request(&identity)
                        && revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::SegmentationCommand::InferenceChanged(false));
                        self.fail(message.to_string());
                    }
                }
            }
        });
    }

    pub(in crate::app) fn start_sam_propagation(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        let workspace = self.workspace_store();
        let prompts = segmentation.prompts().get_untracked();
        let request = SamPropagationRequest {
            prompts,
            image_recipe_revision: self.dataset_runtime().tile_generation().get_untracked(),
            z_start: segmentation.z_start().get_untracked(),
            z_end: segmentation.z_end().get_untracked(),
            direction: segmentation.direction().get_untracked(),
            object_id: 1,
        };
        let generation = self
            .segmentation_store()
            .propagation_generation()
            .wrapping_add(1);
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::PropagationGenerationSet(
                generation,
            ));
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::InferenceChanged(true));
        self.segmentation_store().apply(
            crate::app::SegmentationCommand::PropagationPreviewSelected(None),
        );
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::PropagationMasksLoaded(
                Vec::new(),
            ));
        self.status.set("Preparing SAM z propagation…".into());
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let start_target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamPropagationStart>(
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
                    if self.accepts_workspace_request(&identity) {
                        segmentation
                            .apply(crate::app::SegmentationCommand::InferenceChanged(false));
                        self.fail(message.to_string());
                    }
                    return;
                }
            };
            if !self.accepts_workspace_request(&identity) {
                return;
            }
            let id = status.id.clone();
            segmentation.apply(crate::app::SegmentationCommand::PropagationChanged(Some(
                status.clone(),
            )));
            loop {
                if !self.accepts_workspace_request(&identity)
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
                    let slice_target = api::route_target::<
                        newvolim_api_contracts::endpoints::LegacySamPropagationSlice,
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
                    if !self.accepts_workspace_request(&identity)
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
                                    crate::app::SegmentationCommand::PropagationMaskRecorded((
                                        status.revision,
                                        z,
                                        mask,
                                    )),
                                );
                            }
                            if z == current_z {
                                segmentation.apply(
                                    crate::app::SegmentationCommand::CandidateSelected(
                                        preview.selected_candidate,
                                    ),
                                );
                                segmentation.apply(
                                    crate::app::SegmentationCommand::PreviewChanged(Some(preview)),
                                );
                                segmentation.apply(
                                    crate::app::SegmentationCommand::PropagationPreviewSelected(
                                        Some(z),
                                    ),
                                );
                            }
                        }
                        Err(message) => self.status.set(message.to_string()),
                    }
                }
                segmentation.apply(crate::app::SegmentationCommand::PropagationChanged(Some(
                    status.clone(),
                )));
                self.status.set(format!(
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
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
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
                let status_target = api::route_target::<
                    newvolim_api_contracts::endpoints::LegacySamPropagationStatus,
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
                    Ok(next) if self.accepts_workspace_request(&identity) => status = next,
                    Ok(_) => return,
                    Err(message) => {
                        if self.accepts_workspace_request(&identity) {
                            segmentation
                                .apply(crate::app::SegmentationCommand::InferenceChanged(false));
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
            self.workspace_request_identity(),
            self.segmentation_store().propagation().get_untracked(),
        ) else {
            return;
        };
        let segmentation = self.segmentation_store();
        let workspace = self.workspace_store();
        let correction = SamPropagationCorrection {
            expected_revision: current.revision,
            prompts: self.segmentation_store().prompts().get_untracked(),
            direction: self.segmentation_store().direction().get_untracked(),
        };
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::InferenceChanged(true));
        self.segmentation_store().apply(
            crate::app::SegmentationCommand::PropagationPreviewSelected(None),
        );
        let generation = self
            .segmentation_store()
            .propagation_generation()
            .wrapping_add(1);
        self.segmentation_store()
            .apply(crate::app::SegmentationCommand::PropagationGenerationSet(
                generation,
            ));
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<
                newvolim_api_contracts::endpoints::LegacySamPropagationCorrect,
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
                Ok(status) if self.accepts_workspace_request(&identity) => {
                    // Keep the previous volume preview visible and replace its slices as the
                    // corrected revision arrives. The current slice is fetched first.
                    let current_z = workspace.crosshair.get_untracked()[2];
                    segmentation.apply(crate::app::SegmentationCommand::PropagationChanged(Some(
                        status.clone(),
                    )));
                    let mut slices = status.available_z.clone();
                    slices.sort_unstable_by_key(|z| (*z != current_z, *z));
                    for z in slices {
                        if !self.accepts_workspace_request(&identity)
                            || segmentation.propagation_generation() != generation
                        {
                            return;
                        }
                        let slice_target = api::route_target::<
                            newvolim_api_contracts::endpoints::LegacySamPropagationSlice,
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
                        if !self.accepts_workspace_request(&identity)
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
                                    crate::app::SegmentationCommand::PropagationMaskRecorded((
                                        status.revision,
                                        z,
                                        mask,
                                    )),
                                );
                            }
                            if z == current_z {
                                segmentation.apply(
                                    crate::app::SegmentationCommand::PreviewChanged(Some(preview)),
                                );
                                segmentation.apply(
                                    crate::app::SegmentationCommand::PropagationPreviewSelected(
                                        Some(z),
                                    ),
                                );
                            }
                        }
                    }
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    self.status.set("SAM z correction ready".into());
                }
                Ok(_) => {}
                Err(message) if self.accepts_workspace_request(&identity) => {
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    self.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn cancel_sam_propagation(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            segmentation.propagation().get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        segmentation.apply(crate::app::SegmentationCommand::PropagationGenerationAdvanced);
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamPropagationCancel>(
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
                    if !self.accepts_workspace_request(&identity) {
                        return;
                    }
                    segmentation.apply(crate::app::SegmentationCommand::PropagationChanged(Some(
                        status,
                    )));
                    segmentation.apply(crate::app::SegmentationCommand::PropagationMasksLoaded(
                        Vec::new(),
                    ));
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    self.status.set("SAM z propagation cancelled".into());
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    self.fail(message.to_string())
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn commit_sam_propagation(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            segmentation.propagation().get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let request = SamPropagationCommitRequest {
            expected_revision: current.revision,
            result_name: segmentation.result_name().get_untracked(),
            label_id: segmentation.label_id().get_untracked(),
        };
        segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(true));
        self.status.set("Publishing propagated SAM volume…".into());
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamPropagationCommit>(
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
                    if !self.accepts_workspace_request(&identity) {
                        return;
                    }
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    segmentation.apply(crate::app::SegmentationCommand::PropagationChanged(None));
                    segmentation.apply(
                        crate::app::SegmentationCommand::PropagationPreviewSelected(None),
                    );
                    segmentation.apply(crate::app::SegmentationCommand::PropagationMasksLoaded(
                        Vec::new(),
                    ));
                    segmentation.apply(crate::app::SegmentationCommand::PreviewChanged(None));
                    self.clear_sam_prompts();
                    self.status.set(format!(
                        "Published {} as a 3D object ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    self.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn accept_sam_preview(self) {
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        let (Some(dataset), Some(preview)) = (
            self.dataset.get_untracked(),
            segmentation.preview().get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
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
        segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(true));
        self.status.set("Publishing SAM label…".into());
        spawn_local(async move {
            let prompts = match self
                .sam_wire_prompts(&identity, segmentation, &origin, &dataset, prompts)
                .await
            {
                Ok(prompts) => prompts,
                Err(message) => {
                    if self.accepts_workspace_request(&identity)
                        && prompt_revision == segmentation.prompts().get_untracked().revision
                    {
                        segmentation
                            .apply(crate::app::SegmentationCommand::InferenceChanged(false));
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
            let target = api::route_target::<newvolim_api_contracts::endpoints::LegacySamAccept>(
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
                    if !self.accepts_workspace_request(&identity) {
                        return;
                    }
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    segmentation.apply(crate::app::SegmentationCommand::PreviewChanged(None));
                    segmentation.apply(crate::app::SegmentationCommand::CorrectionsLoaded(
                        Vec::new(),
                    ));
                    segmentation.apply(crate::app::SegmentationCommand::CorrectionRedoLoaded(
                        Vec::new(),
                    ));
                    self.clear_sam_prompts();
                    self.status.set(format!(
                        "Published {} ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) if self.accepts_workspace_request(&identity) => {
                    segmentation.apply(crate::app::SegmentationCommand::InferenceChanged(false));
                    self.fail(message.to_string());
                }
                Err(_) => {}
            }
        });
    }

    pub(in crate::app) fn refresh_layers(self) {
        let Some(dataset) = self.dataset.get() else {
            return;
        };
        let Some(request_identity) = self.workspace_request_identity() else {
            return;
        };
        let annotations = self.annotation_store();
        let origin = self.origin.get();
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target = api::route_target::<
                newvolim_api_contracts::endpoints::LegacyDatasetImageDescriptor,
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
                Ok(descriptor) => {
                    if !self.accepts_workspace_metadata(&request_identity) {
                        return;
                    }
                    if !request_identity
                        .tab_id
                        .authority
                        .matches_descriptor(&descriptor)
                    {
                        self.fail("The dataset publication changed while it was opening; refresh the dataset catalogue");
                        self.rescan_datasets(false);
                        return;
                    }
                    let layers = descriptor.layers.clone();
                    self.constrain_layout_to_shape(descriptor.voxel_shape_xyz);
                    self.workspace_store().geometry_loaded(
                        Some(descriptor.voxel_shape_xyz),
                        descriptor.voxel_spacing_xyz,
                        descriptor.spatial_units_xyz.clone(),
                        descriptor.pyramid_shapes_xyz.clone(),
                    );
                    self.workspace_store()
                        .time_axis_loaded(descriptor.timepoint_count);
                    if !self.dataset_runtime().navigation_seeded() {
                        let center = descriptor
                            .voxel_shape_xyz
                            .map(|extent| (f64::from(extent.saturating_sub(1))) * 0.5);
                        self.workspace_store()
                            .commands()
                            .dispatch(DatasetCommand::FocusMoved(center));
                        self.workspace_store()
                            .commands()
                            .dispatch(DatasetCommand::CrosshairMoved(
                                center.map(|value| value.floor() as u32),
                            ));
                        self.workspace_store()
                            .zoom_restored(PerPlane::from_fn(|_| 1.0));
                        self.dataset_runtime()
                            .apply(crate::app::DatasetRuntimeCommand::NavigationSeeded);
                        let z = self.workspace_store().crosshair.get_untracked()[2];
                        self.segmentation_store().apply(
                            crate::app::SegmentationCommand::PropagationRangeStart(
                                z.saturating_sub(16),
                            ),
                        );
                        self.segmentation_store().apply(
                            crate::app::SegmentationCommand::PropagationRangeEnd(
                                z.saturating_add(16)
                                    .min(descriptor.voxel_shape_xyz[2].saturating_sub(1)),
                            ),
                        );
                        if descriptor.voxel_shape_xyz[2] > 1 {
                            self.presentation_store().apply(
                                crate::app::PresentationCommand::PaneLayoutSelected(
                                    PanePreset::VolumeReview,
                                ),
                            );
                        }
                        let layout_identity = request_identity.clone();
                        request_animation_frame(move || {
                            if !self.accepts_workspace_request(&layout_identity) {
                                return;
                            }
                            self.layout_tick.update(|tick| *tick = tick.wrapping_add(1));
                            self.dataset_runtime().apply(
                                crate::app::DatasetRuntimeCommand::LayoutReadinessChanged(true),
                            );
                            self.request_volume();
                        });
                    }
                    self.cache_image_descriptor(descriptor);
                    self.workspace_store().slice_windows_restored(
                        layers
                            .iter()
                            .flat_map(|layer| {
                                layer.channels.iter().map(move |channel| {
                                    (
                                        (layer.layer_id, channel.source_index),
                                        [channel.window_start, channel.window_end],
                                    )
                                })
                            })
                            .collect(),
                    );
                    let channel_colors = layers
                        .iter()
                        .flat_map(|layer| layer.channels.iter())
                        .map(|channel| channel.color_srgb)
                        .collect::<Vec<_>>();
                    self.workspace_store().image_layers_loaded(layers);
                    self.apply_pending_image_view();

                    // Feature and channel metadata are fetched concurrently. If features won the
                    // race, repeat their automatic assignment now that channel colours are known.
                    let object_names = self
                        .measurement_store()
                        .object_layers()
                        .get_untracked()
                        .into_iter()
                        .map(|layer| layer.summary.name)
                        .collect::<Vec<_>>();
                    let object_colors = assign_distinct_colors(
                        object_names.iter().map(String::as_str),
                        channel_colors.iter().copied(),
                    );
                    for object in self.measurement_store().object_layers().get_untracked() {
                        self.dispatch_feature(FeatureCommand::SetObjectColor {
                            layer: object.id().clone(),
                            value: object_colors[&object.summary.name],
                        });
                    }

                    let annotation_layers = annotations.layers.get_untracked();
                    let annotation_keys = annotation_layers
                        .iter()
                        .map(|layer| format!("{}:{}", layer.id, layer.name))
                        .collect::<Vec<_>>();
                    let annotation_colors = assign_distinct_colors(
                        annotation_keys.iter().map(String::as_str),
                        channel_colors
                            .into_iter()
                            .chain(object_colors.values().copied()),
                    );
                    for (layer, key) in annotation_layers.iter().zip(&annotation_keys) {
                        annotations.change_style_color(layer.id, annotation_colors[key]);
                    }
                    if let Some(id) = annotations.layer.get_untracked() {
                        if let Some(style) = annotations.styles().get(&id) {
                            annotations.change_class_color(style.class_color);
                        }
                    }
                    self.try_apply_pending_shared_view();
                }
                Err(message) => {
                    if self.accepts_workspace_metadata(&request_identity) {
                        self.fail(message.to_string());
                    }
                }
            }
        });
    }

    pub(in crate::app) fn sam_image_recipe(self) -> SamWorkAreaImageRecipe {
        let windows = self.workspace_store().slice_windows.get_untracked();
        SamWorkAreaImageRecipe {
            revision: self.dataset_runtime().tile_generation().get_untracked(),
            channels: self
                .workspace_store()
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
        let Some(identity) = self.workspace_request_identity() else {
            return;
        };
        let segmentation = self.segmentation_store();
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let generation = segmentation.work_areas_generation().wrapping_add(1);
        segmentation.apply(crate::app::SegmentationCommand::WorkAreasGenerationSet(
            generation,
        ));
        spawn_local(async move {
            let empty = newvolim_protocol::NoParameters {};
            let target =
                api::route_target::<newvolim_api_contracts::endpoints::LegacySamWorkAreaList>(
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
                    if self.accepts_workspace_request(&identity)
                        && segmentation.work_areas_generation() == generation =>
                {
                    let sole_area = (areas.len() == 1).then(|| areas[0].id.clone());
                    segmentation.apply(crate::app::SegmentationCommand::WorkAreasLoaded(areas));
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
