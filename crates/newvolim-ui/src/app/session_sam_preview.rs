// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn remember_sam_prompts(self) {
        let current = self.segmentation.prompts.get_untracked();
        self.segmentation.prompt_undo.update(|history| {
            history.push(current);
            if history.len() > 100 {
                history.remove(0);
            }
        });
    }

    pub(super) fn edit_sam_prompts(self, edit: impl FnOnce(&mut SamPromptSet)) {
        self.remember_sam_prompts();
        self.segmentation.prompt_redo.set(Vec::new());
        self.segmentation.preview.set(None);
        self.error.set(None);
        // `SamPromptSet::z` is the index along the work area's cut axis. The name is retained
        // for wire compatibility, but XZ cuts on Y and YZ cuts on X. Using XYZ axis 2 here made
        // every side-plane edit fail durable work-area validation and left Preview racing stale
        // prompts/model state.
        let z = self
            .segmentation
            .work_area
            .get_untracked()
            .map(|area| area.z)
            .unwrap_or_else(|| self.workspace.crosshair.get_untracked()[Axis3::Z.index()]);
        self.segmentation.prompts.update(|prompts| {
            prompts.revision = prompts.revision.wrapping_add(1);
            prompts.z = z;
            edit(prompts);
        });
        self.queue_sam_work_area_save();
        self.status.set("SAM prompts changed; saving…".into());
    }

    pub(super) fn undo_sam_prompt(self) {
        let mut history = self.segmentation.prompt_undo.get_untracked();
        if let Some(previous) = history.pop() {
            self.segmentation.prompt_undo.set(history);
            self.segmentation
                .prompt_redo
                .update(|redo| redo.push(self.segmentation.prompts.get_untracked()));
            self.segmentation.prompts.set(previous);
            self.segmentation.preview.set(None);
            self.queue_sam_work_area_save();
            self.status.set("SAM prompts changed; press Preview".into());
        }
    }

    pub(super) fn redo_sam_prompt(self) {
        let mut redo = self.segmentation.prompt_redo.get_untracked();
        if let Some(next) = redo.pop() {
            self.segmentation.prompt_redo.set(redo);
            self.segmentation
                .prompt_undo
                .update(|history| history.push(self.segmentation.prompts.get_untracked()));
            self.segmentation.prompts.set(next);
            self.segmentation.preview.set(None);
            self.queue_sam_work_area_save();
            self.status.set("SAM prompts changed; press Preview".into());
        }
    }

    pub(super) fn clear_sam_prompts(self) {
        if let (Some(dataset), Some(area)) = (
            self.dataset.get_untracked(),
            self.segmentation.work_area.get_untracked(),
        ) {
            let origin = self.origin.get_untracked();
            spawn_local(async move {
                match delete_json::<SamWorkArea>(&sam_work_area_prompts_url(
                    &origin, &dataset, &area.id,
                ))
                .await
                {
                    Ok(cleared) => {
                        self.segmentation
                            .work_areas_generation
                            .update_value(|generation| *generation = generation.wrapping_add(1));
                        self.segmentation.prompts.set(cleared.prompts.clone());
                        self.segmentation
                            .mask_session
                            .set(Some(cleared.mask.clone()));
                        self.segmentation.mask_tiles.set_value(HashMap::new());
                        self.segmentation.preview.set(None);
                        self.segmentation.work_area.set(Some(cleared.clone()));
                        self.segmentation.work_areas.update(|areas| {
                            if let Some(item) = areas.iter_mut().find(|item| item.id == cleared.id)
                            {
                                *item = cleared;
                            }
                        });
                        self.annotations.draft.set(Vec::new());
                        self.status.set("SAM work area cleared".into());
                    }
                    Err(message) => self.fail(message),
                }
            });
            return;
        }
        self.discard_sam_mask_session();
        self.edit_sam_prompts(|prompts| {
            prompts.points.clear();
            prompts.boxes.clear();
            prompts.mask_strokes.clear();
        });
        self.annotations.draft.set(Vec::new());
    }

    pub(super) fn delete_sam_point(self, index: usize) {
        if index >= self.segmentation.prompts.get_untracked().points.len() {
            return;
        }
        self.edit_sam_prompts(|prompts| {
            prompts.points.remove(index);
        });
        self.status.set("SAM point deleted; press Preview".into());
    }

    pub(super) fn discard_sam_mask_session(self) {
        let session = self.segmentation.mask_session.get_untracked();
        self.segmentation.mask_session.set(None);
        self.segmentation.mask_tiles.set_value(HashMap::new());
        let (Some(session), Some(dataset)) = (session, self.dataset.get_untracked()) else {
            return;
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let _ = delete_request(&sam_mask_session_url(&origin, &dataset, &session.id)).await;
        });
    }

    pub(super) fn finish_sam_polygon(self) {
        let points = self.annotations.draft.get_untracked();
        self.annotations.draft.set(Vec::new());
        if points.len() < 3 {
            return;
        }
        self.edit_sam_prompts(|prompts| {
            prompts.mask_strokes.push(SamMaskStroke {
                mode: SamMaskMode::Add,
                shape: SamMaskShape::Polygon,
                radius_level_zero: 0.0,
                points,
            });
        });
    }

    pub(super) async fn sam_wire_prompts(
        self,
        origin: &str,
        dataset: &str,
        mut prompts: SamPromptSet,
    ) -> Result<SamPromptSet, String> {
        if prompts.mask_strokes.is_empty() {
            if self.segmentation.work_area.get_untracked().is_some() {
                prompts.mask_session =
                    self.segmentation
                        .mask_session
                        .get_untracked()
                        .map(|session| SamMaskSessionRef {
                            id: session.id,
                            revision: session.revision,
                        });
                return Ok(prompts);
            }
            if let Some(session) = self.segmentation.mask_session.get_untracked() {
                delete_request(&sam_mask_session_url(origin, dataset, &session.id)).await?;
                self.segmentation.mask_session.set(None);
                self.segmentation.mask_tiles.set_value(HashMap::new());
            }
            prompts.mask_session = None;
            return Ok(prompts);
        }

        let shape = self
            .workspace
            .voxel_shape
            .get_untracked()
            .ok_or("image dimensions are unavailable for the SAM mask")?;
        let plane = self
            .segmentation
            .work_area
            .get_untracked()
            .map(|area| area.plane)
            .unwrap_or(Plane::Xy);
        let (h_axis, v_axis, _) = plane.axes();
        let plane_shape = [shape[h_axis], shape[v_axis]];
        let wanted = rasterize_sam_mask_tiles(&prompts.mask_strokes, plane_shape);
        let mut state = self.segmentation.mask_session.get_untracked();
        if state.as_ref().is_some_and(|session| session.z != prompts.z) {
            if let Some(old) = state.take() {
                let _ = delete_request(&sam_mask_session_url(origin, dataset, &old.id)).await;
            }
            self.segmentation.mask_session.set(None);
            self.segmentation.mask_tiles.set_value(HashMap::new());
        }
        if state.is_none() {
            state = Some(
                post_json::<SamMaskSessionState, _>(
                    &sam_mask_sessions_url(origin, dataset),
                    &SamMaskSessionCreate { z: prompts.z },
                )
                .await?,
            );
            self.segmentation.mask_tiles.set_value(HashMap::new());
        }
        let mut state = state.expect("SAM mask session was created");
        let previous = self.segmentation.mask_tiles.get_value();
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
            match patch_binary::<SamMaskSessionState>(
                &sam_mask_session_url(origin, dataset, &state.id),
                SAM_MASK_PATCH_CONTENT_TYPE,
                encoded,
            )
            .await
            {
                Ok(next) => state = next,
                Err(message) => {
                    if self.segmentation.work_area.get_untracked().is_none() {
                        let _ =
                            delete_request(&sam_mask_session_url(origin, dataset, &state.id)).await;
                        self.segmentation.mask_session.set(None);
                        self.segmentation.mask_tiles.set_value(HashMap::new());
                    }
                    return Err(message);
                }
            }
        }
        self.segmentation.mask_tiles.set_value(wanted);
        self.segmentation.mask_session.set(Some(state.clone()));
        prompts.mask_session = Some(SamMaskSessionRef {
            id: state.id.clone(),
            revision: state.revision,
        });
        self.segmentation.prompts.update(|current| {
            current.mask_session = Some(SamMaskSessionRef {
                id: state.id.clone(),
                revision: state.revision,
            });
        });
        if let Some(mut area) = self.segmentation.work_area.get_untracked() {
            self.segmentation
                .work_areas_generation
                .update_value(|generation| *generation = generation.wrapping_add(1));
            area.mask = state.clone();
            area.prompts.mask_session = self.segmentation.prompts.get_untracked().mask_session;
            self.segmentation.work_area.set(Some(area.clone()));
            self.segmentation.work_areas.update(|areas| {
                if let Some(item) = areas.iter_mut().find(|item| item.id == area.id) {
                    *item = area;
                }
            });
        }
        prompts.mask_strokes.clear();
        Ok(prompts)
    }

    pub(super) fn request_sam_preview(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let Some(area) = self.segmentation.work_area.get_untracked() else {
            self.fail("Draw or select a SAM work area before Preview");
            return;
        };
        let prompts = self.segmentation.prompts.get_untracked();
        let local_state_not_acknowledged = area.prompts != prompts
            || area.model_revision_id != self.segmentation.model_revision_id.get_untracked();
        if self.segmentation.area_save_inflight.get_untracked()
            || self.segmentation.area_save_dirty.get_untracked()
            || local_state_not_acknowledged
        {
            self.segmentation.preview_after_save.set_value(true);
            self.segmentation.inference.set(true);
            self.status
                .set("Saving SAM prompts, then updating the preview…".into());
            if !self.segmentation.area_save_inflight.get_untracked() {
                self.segmentation.area_save_dirty.set(true);
                self.save_sam_work_area();
            }
            return;
        }
        if !sam_prompts_can_preview(&prompts)
            && !self
                .segmentation
                .mask_session
                .get_untracked()
                .is_some_and(|session| session.tile_count > 0)
        {
            self.fail("Place a positive point, box, or label before Preview");
            return;
        }
        let revision = prompts.revision;
        let image_recipe_revision = self
            .segmentation
            .work_area
            .get_untracked()
            .map(|area| area.image_recipe.revision)
            .unwrap_or_else(|| self.tile_generation.get_untracked());
        self.error.set(None);
        self.segmentation.inference.set(true);
        self.status.set("Updating SAM preview…".into());
        spawn_local(async move {
            let prompts = match self.sam_wire_prompts(&origin, &dataset, prompts).await {
                Ok(prompts) => prompts,
                Err(message) => {
                    if revision == self.segmentation.prompts.get_untracked().revision {
                        self.segmentation.inference.set(false);
                        self.fail(message);
                    }
                    return;
                }
            };
            let request = SamPreviewRequest {
                prompts,
                plane: self
                    .segmentation
                    .work_area
                    .get_untracked()
                    .map(|area| area.plane)
                    .unwrap_or_default(),
                image_recipe_revision,
                model_revision_id: self.segmentation.model_revision_id.get_untracked(),
                work_area_id: self
                    .segmentation
                    .work_area
                    .get_untracked()
                    .map(|area| area.id),
            };
            match post_bytes(&sam_preview_url(&origin, &dataset), &request)
                .await
                .and_then(|bytes| decode_sam_preview_binary(&bytes))
            {
                Ok(response)
                    if response.prompt_revision
                        == self.segmentation.prompts.get_untracked().revision =>
                {
                    self.segmentation.candidate.set(response.selected_candidate);
                    self.segmentation.preview.set(Some(response));
                    self.segmentation.inference.set(false);
                    self.status.set("SAM preview ready".into());
                    self.refresh_sam_work_areas();
                }
                Ok(_) => {
                    if revision == self.segmentation.prompts.get_untracked().revision {
                        self.segmentation.inference.set(false);
                    }
                }
                Err(message) => {
                    if revision == self.segmentation.prompts.get_untracked().revision {
                        self.segmentation.inference.set(false);
                        self.fail(message);
                    }
                }
            }
        });
    }

    pub(super) fn start_sam_propagation(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let prompts = self.segmentation.prompts.get_untracked();
        let request = SamPropagationRequest {
            prompts,
            image_recipe_revision: self.tile_generation.get_untracked(),
            z_start: self.segmentation.z_start.get_untracked(),
            z_end: self.segmentation.z_end.get_untracked(),
            direction: self.segmentation.direction.get_untracked(),
            object_id: 1,
        };
        let generation = self
            .segmentation
            .propagation_generation
            .with_value(|value| value.wrapping_add(1));
        self.segmentation
            .propagation_generation
            .set_value(generation);
        self.segmentation.inference.set(true);
        self.segmentation.propagation_preview_z.set(None);
        self.segmentation.propagation_masks.set(Vec::new());
        self.status.set("Preparing SAM z propagation…".into());
        spawn_local(async move {
            let started = post_json::<SamPropagationStatus, _>(
                &sam_propagations_url(&origin, &dataset),
                &request,
            )
            .await;
            let mut status = match started {
                Ok(status) => status,
                Err(message) => {
                    self.segmentation.inference.set(false);
                    self.fail(message);
                    return;
                }
            };
            let id = status.id.clone();
            self.segmentation.propagation.set(Some(status.clone()));
            loop {
                if self.segmentation.propagation_generation.get_value() != generation {
                    return;
                }
                let current_z = self.workspace.crosshair.get_untracked()[2];
                let loaded = self.segmentation.propagation_masks.get_untracked();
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
                    match get_bytes(&sam_propagation_slice_url(&origin, &dataset, &id, z))
                        .await
                        .and_then(|bytes| decode_sam_preview_binary(&bytes))
                    {
                        Ok(preview) => {
                            if let Some(mask) = preview
                                .candidates
                                .iter()
                                .find(|candidate| candidate.candidate == preview.selected_candidate)
                                .and_then(|candidate| candidate.mask.clone())
                            {
                                self.segmentation.propagation_masks.update(|masks| {
                                    masks.retain(|(_, loaded, _)| *loaded != z);
                                    masks.push((status.revision, z, mask));
                                    masks.sort_unstable_by_key(|(_, z, _)| *z);
                                });
                            }
                            if z == current_z {
                                self.segmentation.candidate.set(preview.selected_candidate);
                                self.segmentation.preview.set(Some(preview));
                                self.segmentation.propagation_preview_z.set(Some(z));
                            }
                        }
                        Err(message) => self.status.set(message),
                    }
                }
                self.segmentation.propagation.set(Some(status.clone()));
                self.status.set(format!(
                    "SAM z propagation: {}/{} slices ({:?})",
                    status.completed, status.total, status.state
                ));
                let all_previews_loaded = status.available_z.iter().all(|z| {
                    self.segmentation
                        .propagation_masks
                        .get_untracked()
                        .iter()
                        .any(|(revision, loaded, _)| *revision == status.revision && loaded == z)
                });
                if status.state.terminal() && all_previews_loaded {
                    self.segmentation.inference.set(false);
                    if let Some(message) = status.error.clone() {
                        self.fail(message);
                    }
                    return;
                }
                gloo_timers::future::TimeoutFuture::new(if status.state.terminal() {
                    0
                } else {
                    250
                })
                .await;
                match get_json::<SamPropagationStatus>(&sam_propagation_url(&origin, &dataset, &id))
                    .await
                {
                    Ok(next) => status = next,
                    Err(message) => {
                        self.segmentation.inference.set(false);
                        self.fail(message);
                        return;
                    }
                }
            }
        });
    }

    pub(super) fn correct_sam_propagation(self) {
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            self.segmentation.propagation.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let correction = SamPropagationCorrection {
            expected_revision: current.revision,
            prompts: self.segmentation.prompts.get_untracked(),
            direction: self.segmentation.direction.get_untracked(),
        };
        self.segmentation.inference.set(true);
        self.segmentation.propagation_preview_z.set(None);
        let generation = self
            .segmentation
            .propagation_generation
            .with_value(|value| value.wrapping_add(1));
        self.segmentation
            .propagation_generation
            .set_value(generation);
        spawn_local(async move {
            match post_json::<SamPropagationStatus, _>(
                &sam_propagation_correct_url(&origin, &dataset, &current.id),
                &correction,
            )
            .await
            {
                Ok(status) => {
                    // Keep the previous volume preview visible and replace its slices as the
                    // corrected revision arrives. The current slice is fetched first.
                    let current_z = self.workspace.crosshair.get_untracked()[2];
                    self.segmentation.propagation.set(Some(status.clone()));
                    let mut slices = status.available_z.clone();
                    slices.sort_unstable_by_key(|z| (*z != current_z, *z));
                    for z in slices {
                        if self.segmentation.propagation_generation.get_value() != generation {
                            return;
                        }
                        if let Ok(preview) = get_bytes(&sam_propagation_slice_url(
                            &origin,
                            &dataset,
                            &current.id,
                            z,
                        ))
                        .await
                        .and_then(|bytes| decode_sam_preview_binary(&bytes))
                        {
                            if let Some(mask) = preview
                                .candidates
                                .iter()
                                .find(|candidate| candidate.candidate == preview.selected_candidate)
                                .and_then(|candidate| candidate.mask.clone())
                            {
                                self.segmentation.propagation_masks.update(|masks| {
                                    masks.retain(|(_, loaded, _)| *loaded != z);
                                    masks.push((status.revision, z, mask));
                                    masks.sort_unstable_by_key(|(_, z, _)| *z);
                                });
                            }
                            if z == current_z {
                                self.segmentation.preview.set(Some(preview));
                                self.segmentation.propagation_preview_z.set(Some(z));
                            }
                        }
                    }
                    self.segmentation.inference.set(false);
                    self.status.set("SAM z correction ready".into());
                }
                Err(message) => {
                    self.segmentation.inference.set(false);
                    self.fail(message);
                }
            }
        });
    }

    pub(super) fn cancel_sam_propagation(self) {
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            self.segmentation.propagation.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        self.segmentation
            .propagation_generation
            .update_value(|value| *value = value.wrapping_add(1));
        spawn_local(async move {
            match delete_json::<SamPropagationStatus>(&sam_propagation_url(
                &origin,
                &dataset,
                &current.id,
            ))
            .await
            {
                Ok(status) => {
                    self.segmentation.propagation.set(Some(status));
                    self.segmentation.propagation_masks.set(Vec::new());
                    self.segmentation.inference.set(false);
                    self.status.set("SAM z propagation cancelled".into());
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn commit_sam_propagation(self) {
        let (Some(dataset), Some(current)) = (
            self.dataset.get_untracked(),
            self.segmentation.propagation.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let request = SamPropagationCommitRequest {
            expected_revision: current.revision,
            result_name: self.segmentation.result_name.get_untracked(),
            label_id: self.segmentation.label_id.get_untracked(),
        };
        self.segmentation.inference.set(true);
        self.status.set("Publishing propagated SAM volume…".into());
        spawn_local(async move {
            match post_json::<SamAcceptResponse, _>(
                &sam_propagation_commit_url(&origin, &dataset, &current.id),
                &request,
            )
            .await
            {
                Ok(result) => {
                    self.segmentation.inference.set(false);
                    self.segmentation.propagation.set(None);
                    self.segmentation.propagation_preview_z.set(None);
                    self.segmentation.propagation_masks.set(Vec::new());
                    self.segmentation.preview.set(None);
                    self.clear_sam_prompts();
                    self.status.set(format!(
                        "Published {} as a 3D object ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) => {
                    self.segmentation.inference.set(false);
                    self.fail(message);
                }
            }
        });
    }

    pub(super) fn accept_sam_preview(self) {
        let (Some(dataset), Some(preview)) = (
            self.dataset.get_untracked(),
            self.segmentation.preview.get_untracked(),
        ) else {
            return;
        };
        let origin = self.origin.get_untracked();
        let prompts = self.segmentation.prompts.get_untracked();
        let prompt_revision = prompts.revision;
        let candidate = self.segmentation.candidate.get_untracked();
        let result_name = self.segmentation.result_name.get_untracked();
        let mode = self.segmentation.accept_mode.get_untracked();
        let label_id =
            (mode != SamAcceptMode::NewResult).then(|| self.segmentation.label_id.get_untracked());
        let schema = self.segmentation.label_schema.get_untracked();
        let annotation_class = schema
            .classes
            .iter()
            .find(|class| class.class_id == self.segmentation.active_class_id.get_untracked())
            .cloned();
        let schema_revision_id = annotation_class
            .as_ref()
            .map(|_| schema.revision_id.clone());
        self.segmentation.inference.set(true);
        self.status.set("Publishing SAM label…".into());
        spawn_local(async move {
            let prompts = match self.sam_wire_prompts(&origin, &dataset, prompts).await {
                Ok(prompts) => prompts,
                Err(message) => {
                    if prompt_revision == self.segmentation.prompts.get_untracked().revision {
                        self.segmentation.inference.set(false);
                        self.fail(message);
                    }
                    return;
                }
            };
            let request = SamAcceptRequest {
                preview: SamPreviewRequest {
                    prompts,
                    plane: self
                        .segmentation
                        .work_area
                        .get_untracked()
                        .map(|area| area.plane)
                        .unwrap_or_default(),
                    image_recipe_revision: preview.image_recipe_revision,
                    model_revision_id: self.segmentation.model_revision_id.get_untracked(),
                    work_area_id: self
                        .segmentation
                        .work_area
                        .get_untracked()
                        .map(|area| area.id),
                },
                candidate,
                result_name,
                corrections: self.segmentation.corrections.get_untracked(),
                annotation_class,
                label_schema_revision_id: schema_revision_id,
                mode,
                label_id,
            };
            match post_json::<SamAcceptResponse, _>(&sam_accept_url(&origin, &dataset), &request)
                .await
            {
                Ok(result) => {
                    self.segmentation.inference.set(false);
                    self.segmentation.preview.set(None);
                    self.segmentation.corrections.set(Vec::new());
                    self.segmentation.correction_redo.set(Vec::new());
                    self.clear_sam_prompts();
                    self.status.set(format!(
                        "Published {} ({} foreground voxels)",
                        result.result_name, result.foreground_voxels
                    ));
                    self.refresh_features();
                }
                Err(message) => {
                    self.segmentation.inference.set(false);
                    self.fail(message);
                }
            }
        });
    }

    pub(super) fn refresh_layers(self) {
        let Some(dataset) = self.dataset.get() else {
            return;
        };
        let Some(request_identity) = self.workspace_request_identity() else {
            return;
        };
        let tab_token = Some(request_identity.token);
        let url = dataset_image_url(&self.origin.get(), &dataset);
        spawn_local(async move {
            match get_json::<DatasetImageDescriptor>(&url).await {
                Ok(descriptor) => {
                    if !self.accepts_workspace_metadata(&request_identity)
                        || descriptor.dataset_id != request_identity.workspace.dataset_id.0
                        || descriptor.publication != request_identity.workspace.publication
                        || !self.workspace.rebind_source_revision(
                            &request_identity.workspace.dataset_id,
                            request_identity.workspace.publication,
                            descriptor.source_revision.clone(),
                        )
                    {
                        return;
                    }
                    let layers = descriptor.layers.clone();
                    self.workspace
                        .source_revision
                        .set(descriptor.source_revision.clone());
                    self.workspace
                        .voxel_shape
                        .set(Some(descriptor.voxel_shape_xyz));
                    self.constrain_layout_to_shape(descriptor.voxel_shape_xyz);
                    self.workspace
                        .voxel_spacing
                        .set(descriptor.voxel_spacing_xyz);
                    self.workspace
                        .spatial_units
                        .set(descriptor.spatial_units_xyz.clone());
                    self.workspace
                        .pyramid_shapes_xyz
                        .set(descriptor.pyramid_shapes_xyz.clone());
                    self.workspace
                        .timepoint_count
                        .set(descriptor.timepoint_count.max(1));
                    if !self.navigation_seeded.get_value() {
                        let center = descriptor
                            .voxel_shape_xyz
                            .map(|extent| (f64::from(extent.saturating_sub(1))) * 0.5);
                        self.workspace.focus.set(center);
                        self.workspace
                            .crosshair
                            .set(center.map(|value| value.floor() as u32));
                        self.workspace.zoom_2d.set(PerPlane::from_fn(|_| 1.0));
                        self.navigation_seeded.set_value(true);
                        let z = self.workspace.crosshair.get_untracked()[2];
                        self.segmentation.z_start.set(z.saturating_sub(16));
                        self.segmentation.z_end.set(
                            z.saturating_add(16)
                                .min(descriptor.voxel_shape_xyz[2].saturating_sub(1)),
                        );
                        if descriptor.voxel_shape_xyz[2] > 1 {
                            self.pane_preset.set(PanePreset::VolumeReview);
                        }
                        request_animation_frame(move || {
                            self.layout_tick.update(|tick| *tick = tick.wrapping_add(1));
                            self.dataset_layout_ready.set(true);
                            self.request_volume();
                        });
                    }
                    self.cache_image_descriptor(descriptor);
                    self.workspace.slice_windows.set(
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
                    self.workspace.layers.set(layers);
                    self.apply_pending_image_view(&dataset);

                    // Feature and channel metadata are fetched concurrently. If features won the
                    // race, repeat their automatic assignment now that channel colours are known.
                    let object_names = self
                        .measurements
                        .object_layers
                        .get_untracked()
                        .into_iter()
                        .map(|layer| layer.summary.name)
                        .collect::<Vec<_>>();
                    let object_colors = assign_distinct_colors(
                        object_names.iter().map(String::as_str),
                        channel_colors.iter().copied(),
                    );
                    self.measurements.object_layers.update(|objects| {
                        for object in objects {
                            object.color = object_colors[&object.summary.name];
                        }
                    });

                    let annotation_layers = self.annotations.layers.get_untracked();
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
                    self.annotations.styles.update_value(|styles| {
                        for (layer, key) in annotation_layers.iter().zip(&annotation_keys) {
                            styles.entry(layer.id).or_default().class_color =
                                annotation_colors[key];
                        }
                    });
                    if let Some(id) = self.annotations.layer.get_untracked() {
                        if let Some(style) = self.annotations.styles.get_value().get(&id) {
                            self.annotations.class_color.set(style.class_color);
                        }
                    }
                    self.try_apply_pending_shared_view();
                    self.finish_tab_metadata(&dataset, tab_token, MetadataPart::Image);
                }
                Err(message) => {
                    if self.accepts_workspace_metadata(&request_identity) {
                        self.fail_tab_metadata(&dataset, tab_token, MetadataPart::Image);
                        self.fail(message);
                    }
                }
            }
        });
    }

    pub(super) fn sam_image_recipe(self) -> SamWorkAreaImageRecipe {
        let windows = self.workspace.slice_windows.get_untracked();
        SamWorkAreaImageRecipe {
            revision: self.tile_generation.get_untracked(),
            channels: self
                .workspace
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

    pub(super) fn refresh_sam_work_areas(self) {
        let (Some(dataset), origin) = (self.dataset.get_untracked(), self.origin.get_untracked())
        else {
            return;
        };
        let generation = self
            .segmentation
            .work_areas_generation
            .get_value()
            .wrapping_add(1);
        self.segmentation
            .work_areas_generation
            .set_value(generation);
        spawn_local(async move {
            match get_json::<Vec<SamWorkArea>>(&sam_work_areas_url(&origin, &dataset)).await {
                Ok(areas)
                    if self.dataset.get_untracked().as_ref() == Some(&dataset)
                        && self.segmentation.work_areas_generation.get_value() == generation =>
                {
                    let sole_area = (areas.len() == 1).then(|| areas[0].id.clone());
                    self.segmentation.work_areas.set(areas);
                    // A persisted work area being visible in the sidebar while every prompt tool
                    // is disabled looks like a broken editor. With no choice to resolve, make the
                    // sole area active immediately. Multiple areas still require an explicit
                    // selection because changing the active plane/focus is consequential.
                    if self.segmentation.work_area.get_untracked().is_none() {
                        if let Some(id) = sole_area {
                            self.select_sam_work_area(Some(id));
                        }
                    }
                }
                Ok(_) => {}
                Err(message) => self.fail(message),
            }
        });
    }
}
