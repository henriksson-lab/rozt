// Extracted mechanically by rust-refactor; replace this compatibility import with explicit dependencies.
use super::*;

impl Session {
    pub(super) fn refresh_jobs(self) {
        if !self.job_store.begin_refresh() {
            return;
        }
        let origin = self.origin.get_untracked();
        let connection_generation = self.connection_generation.get_value();
        spawn_local(async move {
            let definitions =
                get_json::<Vec<JobDefinitionSummary>>(&job_definitions_url(&origin)).await;
            let output_roots =
                get_json::<Vec<JobOutputRootSummary>>(&job_output_roots_url(&origin)).await;
            let datasets = get_json::<DatasetList>(&datasets_url(&origin)).await;
            let models = get_json::<Vec<SegmentationModelRevision>>(&models_url(&origin)).await;
            // Fetch volatile summaries last. Definitions, the catalog and models can take much
            // longer, and an early job snapshot must not overwrite newer websocket state.
            let projection = get_json::<JobProjectionEvent>(&job_projection_url(&origin)).await;
            if !self.accepts_connection(connection_generation, &origin) {
                return;
            }
            match (projection, definitions, output_roots, datasets, models) {
                (Ok(projection), Ok(definitions), Ok(output_roots), Ok(datasets), Ok(models)) => {
                    let jobs = self
                        .job_store
                        .apply_projection(projection)
                        .unwrap_or_else(|| self.job_store.jobs.get_untracked());
                    let active_preview = self
                        .job_store
                        .label_preview
                        .get_untracked()
                        .map(|preview| preview.job_id);
                    let active_preview_state = active_preview
                        .as_ref()
                        .and_then(|id| jobs.iter().find(|job| &job.id == id).map(|job| job.state));
                    if self
                        .job_store
                        .pending_submission
                        .get_untracked()
                        .is_some_and(|pending| {
                            !pending.expected_job_ids.is_empty()
                                && pending
                                    .expected_job_ids
                                    .iter()
                                    .all(|id| jobs.iter().any(|job| &job.id == id))
                        })
                    {
                        self.job_store.pending_submission.set(None);
                    }
                    self.track_pyramid_job(&jobs);
                    self.refresh_completed_in_place_job_outputs(&jobs);
                    self.job_store.definitions.set(definitions);
                    self.job_store.output_roots.set(output_roots);
                    self.segmentation.models.set(models);
                    self.apply_dataset_list(datasets);
                    if let Some(id) = active_preview {
                        if matches!(
                            active_preview_state,
                            Some(
                                JobLifecycleState::Starting
                                    | JobLifecycleState::Running
                                    | JobLifecycleState::Paused
                                    | JobLifecycleState::AwaitingReview
                            )
                        ) {
                            if active_preview_state == Some(JobLifecycleState::AwaitingReview) {
                                if let Ok(preview) = get_json::<JobLabelPreviewSummary>(
                                    &job_label_preview_url(&origin, &id),
                                )
                                .await
                                {
                                    if self.accepts_connection(connection_generation, &origin) {
                                        self.job_store.label_preview.set(Some(preview));
                                    } else {
                                        return;
                                    }
                                }
                            }
                            self.tile_generation
                                .update(|value| *value = value.wrapping_add(1));
                        } else {
                            self.job_store.label_preview.set(None);
                        }
                    }
                    // A selected job has its own lightweight progress/detail poll. Re-selecting it
                    // here would restart that poll and re-download its logs on every notification.
                }
                (Err(message), _, _, _, _)
                | (_, Err(message), _, _, _)
                | (_, _, Err(message), _, _)
                | (_, _, _, Err(message), _)
                | (_, _, _, _, Err(message)) => self.fail(message),
            }
            self.job_store.finish_refresh();
        });
    }

    /// Recover the authoritative revisioned projection after reconnect. Normal updates arrive as
    /// websocket deltas and never trigger a list/detail poll.
    pub(super) fn refresh_job_projection(self) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<JobProjectionEvent>(&job_projection_url(&origin)).await {
                Ok(event) => self.apply_job_projection(event),
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn apply_job_projection(self, event: JobProjectionEvent) {
        let Some(jobs) = self.job_store.apply_projection(event) else {
            return;
        };
        if self
            .job_store
            .pending_submission
            .get_untracked()
            .is_some_and(|pending| {
                !pending.expected_job_ids.is_empty()
                    && pending
                        .expected_job_ids
                        .iter()
                        .all(|id| jobs.iter().any(|job| &job.id == id))
            })
        {
            self.job_store.pending_submission.set(None);
        }
        self.track_pyramid_job(&jobs);
        self.refresh_completed_in_place_job_outputs(&jobs);
    }

    /// Reconcile an active dataset after any job which mutates it in place. Output placement is
    /// the contract; enumerating definition IDs here made new producers silently miss refreshes.
    pub(super) fn refresh_completed_in_place_job_outputs(self, jobs: &[JobSummary]) {
        let Some(active) = self.dataset.get_untracked() else {
            return;
        };
        let mut refresh = false;
        for job in jobs {
            if job.state != JobLifecycleState::Succeeded
                || job.input_dataset.0 != active
                || !matches!(job.output, JobOutputTarget::InInputDataset { .. })
                || self.job_store.outputs_seen.get_value().contains(&job.id)
            {
                continue;
            }
            self.job_store.outputs_seen.update_value(|seen| {
                seen.insert(job.id.clone());
            });
            refresh = true;
        }
        if !refresh {
            return;
        }
        self.refresh_layers();
        self.refresh_features();

        // Publication and cache invalidation are ordered on the server, but a proxy or an older
        // server can briefly return the prior manifest. One bounded reconciliation pass avoids
        // leaving the tab stale without introducing an ongoing poll.
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(750).await;
            if self.dataset.get_untracked().as_deref() == Some(active.as_str()) {
                self.refresh_features();
            }
        });
    }

    pub(super) fn set_model_alias(self, alias: String, revision_id: String) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        spawn_local(async move {
            match post_json::<Vec<SegmentationModelRevision>, _>(
                &model_aliases_url(&origin),
                &ModelAliasRequest { alias, revision_id },
            )
            .await
            {
                Ok(models) => self.segmentation.models.set(models),
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn set_model_archived(self, model_id: String, revision_id: String, archived: bool) {
        let origin = self.origin.get_untracked();
        self.error.set(None);
        spawn_local(async move {
            match post_json::<Vec<SegmentationModelRevision>, _>(
                &model_archive_url(&origin, &model_id, &revision_id),
                &ModelArchiveRequest { archived },
            )
            .await
            {
                Ok(models) => self.segmentation.models.set(models),
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn open_jobs_socket(self) {
        let generation = self.job_store.socket_generation.get_value().wrapping_add(1);
        self.job_store.socket_generation.set_value(generation);
        if let Some(socket) = self.job_store.socket.get_value() {
            let _ = socket.borrow().ws.close();
        }
        let origin = self.origin.get_untracked();
        let connection_generation = self.connection_generation.get_value();
        let url = jobs_socket_url(&origin);
        let Ok(ws) = web_sys::WebSocket::new(&url) else {
            return;
        };
        let socket = Rc::new(RefCell::new(Socket {
            ws: ws.clone(),
            open: false,
            queued_binary: Vec::new(),
            _closures: Vec::new(),
        }));
        let mut closures = Vec::new();
        let on_open = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {});
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        closures.push(on_open);
        let message_origin = origin.clone();
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            if self.job_store.socket_generation.get_value() != generation
                || !self.accepts_connection(connection_generation, &message_origin)
            {
                return;
            }
            let Ok(event) = event.dyn_into::<web_sys::MessageEvent>() else {
                return;
            };
            if let Some(projection) = event
                .data()
                .as_string()
                .and_then(|text| serde_json::from_str::<JobProjectionEvent>(&text).ok())
            {
                self.apply_job_projection(projection);
            }
        });
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        closures.push(on_message);
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.job_store.socket_generation.get_value() != generation {
                return;
            }
            self.job_store.socket.set_value(None);
            let origin = origin.clone();
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(1_500).await;
                if self.job_store.socket_generation.get_value() == generation
                    && self.accepts_connection(connection_generation, &origin)
                    && self
                        .auth_session
                        .get_untracked()
                        .is_some_and(|auth| !auth.required || auth.authenticated)
                {
                    self.open_jobs_socket();
                }
            });
        });
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        closures.push(on_close);
        socket.borrow_mut()._closures = closures;
        self.job_store.socket.set_value(Some(socket));
    }

    pub(super) fn invalidate_selected_job_request(self) {
        self.job_store.invalidate_selected_request();
    }

    /// Close the editor synchronously and put an acknowledgement in the job list before the
    /// network request starts. Returning false makes repeated clicks harmless even if a browser
    /// delivers two click events before it redraws the disabled button.
    pub(super) fn begin_job_submission(self, definition_id: &str, count: usize) -> bool {
        if self.job_store.pending_submission.get_untracked().is_some() {
            return false;
        }
        let display_name = self
            .job_store
            .definitions
            .get_untracked()
            .into_iter()
            .find(|definition| definition.id == definition_id)
            .map(|definition| definition.name)
            .unwrap_or_else(|| definition_id.to_owned());
        let form_kind = job_kind_for_definition(definition_id)
            .unwrap_or_default()
            .to_owned();
        self.job_store
            .pending_submission
            .set(Some(PendingJobSubmission {
                display_name,
                message: format!(
                    "Submitting {count} job{}…",
                    if count == 1 { "" } else { "s" }
                ),
                count,
                expected_job_ids: Vec::new(),
                form_kind,
            }));
        self.job_store.new_kind.set(String::new());
        self.job_store.selected.set(None);
        self.invalidate_selected_job_request();
        self.error.set(None);
        true
    }

    pub(super) fn job_submission_failed(self, message: String) {
        if let Some(pending) = self.job_store.pending_submission.get_untracked() {
            self.job_store.new_kind.set(pending.form_kind);
        }
        self.job_store.pending_submission.set(None);
        self.fail(message);
    }

    pub(super) fn job_submission_accepted(self, summary: JobSummary) {
        self.job_store.jobs.update(|jobs| {
            if !jobs.iter().any(|job| job.id == summary.id) {
                jobs.insert(0, summary);
            }
        });
        self.job_store.pending_submission.set(None);
        self.refresh_job_projection();
    }

    /// Submit one homogeneous map job per selected image. Catalog handoffs, direct Jobs-page
    /// selection, immutable definition versions, draft revisions, and optimistic UI state all go
    /// through this path so bulk-capable forms cannot drift apart.
    pub(super) fn submit_job_batch(
        self,
        definition_id: &'static str,
        ids: Vec<String>,
        payload: serde_json::Value,
        draft: Option<JobLaunchDraft>,
    ) {
        let Some(definition) = self
            .job_store
            .definitions
            .get_untracked()
            .into_iter()
            .find(|definition| definition.id == definition_id)
        else {
            self.fail(format!("Job definition {definition_id} is unavailable."));
            return;
        };
        if ids.is_empty() || !self.begin_job_submission(definition_id, ids.len()) {
            return;
        }
        let draft_matches = draft.as_ref().is_some_and(|draft| {
            draft.definition_id.0 == definition_id && dataset_ids_from_inputs(&draft.inputs) == ids
        });
        let request = JobBatchSubmission {
            definition_id: JobDefinitionId(definition.id),
            definition_version: JobDefinitionVersion(definition.version),
            launch_draft_id: draft_matches.then(|| draft.as_ref().unwrap().id.clone()),
            launch_draft_revision: draft_matches.then(|| draft.as_ref().unwrap().revision),
            inputs: if draft_matches {
                draft
                    .as_ref()
                    .expect("matching draft exists")
                    .inputs
                    .clone()
            } else {
                job_dataset_inputs(definition_id, &ids)
            },
            payload,
            output: if definition_id == "analysis.bead-layer-distance" {
                RequestedOutputPlacement::InputDataset {
                    namespace: String::new(),
                    conflict_policy: JobOutputConflictPolicy::Replace,
                }
            } else {
                RequestedOutputPlacement::DefinitionDefault
            },
            resources: RequestedJobResources {
                profile_id: definition.profile.profile_id,
                maximum_memory_per_node: Some(definition.profile.maximum_memory_per_node),
            },
        };
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match post_json::<JobBatchSubmissionResult, _>(&job_batches_url(&origin), &request)
                .await
            {
                Ok(batch) => {
                    self.job_store.pending_submission.update(|pending| {
                        if let Some(pending) = pending {
                            pending.expected_job_ids =
                                batch.jobs.iter().map(|job| job.job_id.0.clone()).collect();
                            pending.message = format!(
                                "Accepted {} job{}; loading status…",
                                batch.jobs.len(),
                                if batch.jobs.len() == 1 { "" } else { "s" }
                            );
                        }
                    });
                    self.refresh_job_projection();
                }
                Err(message) => self.job_submission_failed(message),
            }
        });
    }

    /// Follow the viewer's pyramid job through a fresh job list: progress while it runs, and on
    /// success reopen the dataset (the server has already dropped its cached session).
    pub(super) fn track_pyramid_job(self, jobs: &[JobSummary]) {
        let Some(tracked) = self.job_store.pyramid.get_untracked() else {
            return;
        };
        let Some(job) = jobs.iter().find(|job| job.id == tracked.id) else {
            return;
        };
        if job.state == JobLifecycleState::Succeeded {
            self.job_store.pyramid.set(None);
            self.notice
                .set(Some(format!("Pyramid built: {}", job.progress.message)));
            if self.dataset.get_untracked().as_deref() == Some(tracked.dataset.as_str()) {
                self.reload_dataset();
            }
            return;
        }
        self.job_store.pyramid.set(Some(PyramidJobView {
            state: job.state,
            percent: (job.progress.total > 0)
                .then(|| job.progress.completed as f64 / job.progress.total as f64),
            message: job
                .error
                .clone()
                .unwrap_or_else(|| job.progress.message.clone()),
            ..tracked
        }));
    }

    pub(super) fn whole_image_sam_job(
        self,
        dataset: String,
        payload: SamWholeImageJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<SamWholeImageJob>(dataset, payload, output);
    }

    pub(super) fn train_sam_decoder_job(self, dataset: String, payload: TrainSamDecoderJobPayload) {
        self.submit_typed_job::<TrainSamDecoderJob>(dataset, payload, JobOutputTarget::default());
    }

    pub(super) fn cellpose_job(
        self,
        dataset: String,
        payload: CellposeJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<CellposeJob>(dataset, payload, output);
    }

    pub(super) fn stardist_job(
        self,
        dataset: String,
        payload: StardistJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<StardistJob>(dataset, payload, output);
    }

    pub(super) fn register_merge_job(
        self,
        dataset: String,
        payload: RegisterMergeJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<RegisterMergeJob>(dataset, payload, output);
    }

    pub(super) fn build_collection_job(
        self,
        dataset: String,
        payload: BuildCollectionJobPayload,
        output: JobOutputTarget,
    ) {
        self.submit_typed_job::<BuildCollectionJob>(dataset, payload, output);
    }

    pub(super) fn submit_typed_job<D: JobDefinition>(
        self,
        dataset: String,
        payload: D::Payload,
        output: JobOutputTarget,
    ) {
        let definition = D::KIND.id();
        if !self.begin_job_submission(definition, 1) {
            return;
        }
        let origin = self.origin.get_untracked();
        let request = match JobSubmission::typed::<D>(dataset, &payload, output) {
            Ok(request) => request,
            Err(error) => {
                self.job_submission_failed(format!(
                    "Could not serialize {definition} payload: {error}"
                ));
                return;
            }
        };
        spawn_local(async move {
            match post_json::<JobSummary, _>(&jobs_url(&origin), &request).await {
                Ok(summary) => self.job_submission_accepted(summary),
                Err(message) => self.job_submission_failed(message),
            }
        });
    }

    pub(super) fn select_job(self, id: String) {
        update_workspace_url(WorkspacePage::Jobs, None, Some(&id));
        close_job_diagnostic_sections();
        self.job_store.selected_target.set_value(Some(id.clone()));
        let generation = self
            .job_store
            .selected_generation
            .try_update_value(|generation| {
                *generation = generation.wrapping_add(1);
                *generation
            })
            .unwrap_or_default();
        self.job_store.selected.set(None);
        self.job_store.selected_events.set(Vec::new());
        self.job_store.selected_stdout.set(String::new());
        self.job_store.selected_stderr.set(String::new());
        self.job_store.diagnostics_loaded_for.set_value(None);
        let origin = self.origin.get_untracked();
        let detail_id = id.clone();
        spawn_local(async move {
            match get_json::<JobDetail>(&job_url(&origin, &detail_id)).await {
                Ok(mut detail)
                    if self.job_store.selected_generation.get_value() == generation
                        && self.job_store.selected_target.get_value().as_deref()
                            == Some(detail_id.as_str()) =>
                {
                    // The projection can advance while static detail is in flight. Never let its
                    // embedded snapshot roll lifecycle/progress/capabilities back.
                    if let Some(summary) = self
                        .job_store
                        .jobs
                        .get_untracked()
                        .into_iter()
                        .find(|summary| summary.id == detail_id)
                    {
                        detail.summary = summary;
                    }
                    self.job_store.selected.set(Some(detail));
                    request_animation_frame(close_job_diagnostic_sections);
                }
                Err(message) if self.job_store.selected_generation.get_value() == generation => {
                    self.fail(message)
                }
                _ => {}
            }
        });
    }

    /// Diagnostics are intentionally lazy. Merely selecting a job transfers only its static
    /// detail; logs and Blockflow events load when the user opens the corresponding panel.
    pub(super) fn load_job_diagnostics(self, id: String) {
        if self.job_store.selected_target.get_value().as_deref() != Some(id.as_str()) {
            return;
        }
        if self.job_store.diagnostics_loaded_for.get_value().as_deref() == Some(id.as_str()) {
            return;
        }
        self.job_store
            .diagnostics_loaded_for
            .set_value(Some(id.clone()));
        let generation = self.job_store.selected_generation.get_value();
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let events = get_json::<JobEventPage>(&job_events_url(&origin, &id, 0, 200)).await;
            let stdout =
                get_json::<JobLogSlice>(&job_log_url(&origin, &id, "stdout", 0, 1024 * 1024)).await;
            let stderr =
                get_json::<JobLogSlice>(&job_log_url(&origin, &id, "stderr", 0, 1024 * 1024)).await;
            if self.job_store.selected_generation.get_value() == generation
                && self.job_store.selected_target.get_value().as_deref() == Some(id.as_str())
            {
                self.job_store
                    .selected_events
                    .set(events.map(|page| page.events).unwrap_or_default());
                self.job_store
                    .selected_stdout
                    .set(stdout.map(|slice| slice.text).unwrap_or_default());
                self.job_store
                    .selected_stderr
                    .set(stderr.map(|slice| slice.text).unwrap_or_default());
            }
        });
    }

    pub(super) fn download_job_log(self, id: String, stream: &'static str) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<JobLogSlice>(&job_log_url(&origin, &id, stream, 0, 1024 * 1024)).await
            {
                Ok(slice) => {
                    if let Err(message) = download_bytes(
                        slice.text.as_bytes(),
                        &format!("rozt-job-{id}-{stream}.log"),
                    ) {
                        self.fail(message);
                    }
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn open_job_label_preview(self, id: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match get_json::<JobLabelPreviewSummary>(&job_label_preview_url(&origin, &id)).await {
                Ok(preview) => {
                    let level_zero_tiles = preview.shape_xyz[0].div_ceil(512) as u64
                        * preview.shape_xyz[1].div_ceil(512) as u64;
                    self.open(preview.input_dataset.0.clone());
                    self.job_store.label_preview.set(Some(preview));
                    self.tile_generation
                        .update(|value| *value = value.wrapping_add(1));
                    self.status.set(if level_zero_tiles > 64 {
                        "SAM preview opened; zoom in to load completed regions (at most 64 live tiles at once)".into()
                    } else {
                        "Showing the staged SAM result; Publish or Reject it from Jobs".into()
                    });
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn job_action(self, id: String, action: &'static str) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            let result =
                post_json::<JobSummary, _>(&job_action_url(&origin, &id, action), &()).await;
            match result {
                Ok(_) => {
                    if self
                        .job_store
                        .label_preview
                        .get_untracked()
                        .as_ref()
                        .is_some_and(|preview| preview.job_id == id)
                    {
                        self.job_store.label_preview.set(None);
                        self.tile_generation
                            .update(|value| *value = value.wrapping_add(1));
                    }
                    self.job_store.selected.set(None);
                    self.invalidate_selected_job_request();
                    self.refresh_jobs();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn clear_job(self, id: String) {
        let origin = self.origin.get_untracked();
        spawn_local(async move {
            match delete_request(&job_url(&origin, &id)).await {
                Ok(()) => {
                    self.job_store.selected.set(None);
                    self.invalidate_selected_job_request();
                    self.refresh_jobs();
                }
                Err(message) => self.fail(message),
            }
        });
    }

    pub(super) fn clear_completed_jobs(self) {
        let origin = self.origin.get_untracked();
        let completed = self
            .job_store
            .jobs
            .get_untracked()
            .iter()
            .filter(|job| job.capabilities.can_clear)
            .map(|job| job.id.clone())
            .collect::<HashSet<_>>();
        if completed.is_empty() {
            return;
        }

        // Clearing job directories can involve substantial diagnostic output. Reflect the
        // requested state immediately; the DELETE response is authoritative and carries the IDs
        // that were actually retired, so a second broad jobs/datasets/models refresh is needless.
        self.job_store
            .jobs
            .update(|jobs| jobs.retain(|job| !completed.contains(&job.id)));
        let selected_was_cleared = self
            .job_store
            .selected
            .get_untracked()
            .as_ref()
            .is_some_and(|detail| completed.contains(&detail.summary.id));
        if selected_was_cleared {
            self.job_store.selected.set(None);
            self.invalidate_selected_job_request();
            self.job_store.selected_events.set(Vec::new());
            self.job_store.selected_stdout.set(String::new());
            self.job_store.selected_stderr.set(String::new());
        }
        let preview_was_cleared = self
            .job_store
            .label_preview
            .get_untracked()
            .as_ref()
            .is_some_and(|preview| completed.contains(&preview.job_id));
        if preview_was_cleared {
            self.job_store.label_preview.set(None);
            self.tile_generation
                .update(|value| *value = value.wrapping_add(1));
        }
        self.error.set(None);
        self.status
            .set(format!("Clearing {} completed jobs…", completed.len()));
        spawn_local(async move {
            match delete_json::<Vec<String>>(&completed_jobs_url(&origin)).await {
                Ok(cleared) => {
                    let cleared = cleared.into_iter().collect::<HashSet<_>>();
                    self.job_store
                        .jobs
                        .update(|jobs| jobs.retain(|job| !cleared.contains(&job.id)));
                    self.status
                        .set(format!("Cleared {} completed jobs", cleared.len()));
                }
                Err(message) => {
                    // The request may have failed after a partial server-side change. Re-read
                    // authoritative state instead of restoring a stale optimistic snapshot.
                    self.fail(message);
                    self.refresh_jobs();
                }
            }
        });
    }
}
