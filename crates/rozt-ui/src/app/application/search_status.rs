//! Requests and live refresh for the search status page.
//!
//! One coordinator per mounted page. A refresh loop runs while the page is mounted: every few
//! seconds while the search manager is live, slowly otherwise (to notice a new run). Unmounting
//! bumps the generation, which ends the loop.

use crate::app::services::http_client::{get_route, post_route};
use crate::search_status_model::{freshness, poll_interval_ms};
use leptos::prelude::*;
use leptos::task::spawn_local;
use rozt_api_contracts::endpoints::{
    JobDefinitions, ListJobs, SearchEventsQuery, SearchSnapshotQuery, SearchSourcePath,
    SearchStatusAnswer, SearchStatusEvents, SearchStatusQuestions, SearchStatusSnapshot,
    SearchStatusSources, SearchStatusWithdraw, SubmitJob,
};
use rozt_protocol::{DatasetId, JobOutputTarget, JobSubmission, JobSummary, NoParameters};
use rozt_search_status::api::{
    AnswerRequest, EventPage, KindCount, QuestionQueue, SearchJobPayload, SnapshotResponse,
    SourceSummary, WithdrawRequest,
};
use rozt_search_status::Event;

/// Job definition ID of the generic external search job.
pub(in crate::app) const SEARCH_JOB_DEFINITION: &str = "search.external";
const EVENT_PAGE: u32 = 150;

#[derive(Clone, Copy)]
pub(in crate::app) struct SearchStatusCoordinator {
    origin: StoredValue<String>,
    generation: StoredValue<u64>,
    pub(in crate::app) sources: RwSignal<Vec<SourceSummary>>,
    pub(in crate::app) sources_loaded: RwSignal<bool>,
    pub(in crate::app) selected: RwSignal<Option<String>>,
    /// A past run from the header's history; `None` is the newest snapshot.
    pub(in crate::app) run: RwSignal<Option<String>>,
    pub(in crate::app) snapshot: RwSignal<Option<SnapshotResponse>>,
    pub(in crate::app) questions: RwSignal<Option<QuestionQueue>>,
    pub(in crate::app) events: RwSignal<Vec<Event>>,
    pub(in crate::app) events_next_before: RwSignal<Option<u64>>,
    pub(in crate::app) events_newest: RwSignal<Option<u64>>,
    pub(in crate::app) event_kinds: RwSignal<Vec<KindCount>>,
    pub(in crate::app) events_matching: RwSignal<u64>,
    pub(in crate::app) filter_kinds: RwSignal<Vec<String>>,
    pub(in crate::app) filter_levels: RwSignal<Vec<String>>,
    pub(in crate::app) filter_text: RwSignal<String>,
    pub(in crate::app) error: RwSignal<Option<String>>,
    pub(in crate::app) notice: RwSignal<Option<String>>,
    pub(in crate::app) busy: RwSignal<bool>,
    pub(in crate::app) search_job_available: RwSignal<bool>,
    /// Search jobs of the selected source, newest first.
    pub(in crate::app) jobs: RwSignal<Vec<JobSummary>>,
    /// Fittings that belong to the selected source (question -> arrangement links).
    pub(in crate::app) fittings: RwSignal<Vec<rozt_fitting::api::FittingSummary>>,
}

fn source_path(id: &str) -> SearchSourcePath {
    SearchSourcePath { id: id.to_owned() }
}

impl SearchStatusCoordinator {
    pub(in crate::app) fn new(origin: String) -> Self {
        Self {
            origin: StoredValue::new(origin),
            generation: StoredValue::new(0),
            sources: RwSignal::new(Vec::new()),
            sources_loaded: RwSignal::new(false),
            selected: RwSignal::new(None),
            run: RwSignal::new(None),
            snapshot: RwSignal::new(None),
            questions: RwSignal::new(None),
            events: RwSignal::new(Vec::new()),
            events_next_before: RwSignal::new(None),
            events_newest: RwSignal::new(None),
            event_kinds: RwSignal::new(Vec::new()),
            events_matching: RwSignal::new(0),
            filter_kinds: RwSignal::new(Vec::new()),
            filter_levels: RwSignal::new(Vec::new()),
            filter_text: RwSignal::new(String::new()),
            error: RwSignal::new(None),
            notice: RwSignal::new(None),
            busy: RwSignal::new(false),
            search_job_available: RwSignal::new(false),
            jobs: RwSignal::new(Vec::new()),
            fittings: RwSignal::new(Vec::new()),
        }
    }

    fn origin(self) -> Option<String> {
        self.origin.try_get_value()
    }

    fn fail(self, message: impl Into<String>) {
        let _ = self.error.try_set(Some(message.into()));
    }

    /// Load the source list, select `initial` (or the first source) and start live refresh.
    pub(in crate::app) fn start(self, initial: Option<String>, run: Option<String>) {
        let generation = self.generation.get_value() + 1;
        self.generation.set_value(generation);
        spawn_local(async move {
            self.load_sources().await;
            self.load_definitions().await;
            let pick = initial.clone()
                .filter(|id| self.sources.get_untracked().iter().any(|s| &s.id == id))
                .or_else(|| self.sources.get_untracked().first().map(|s| s.id.clone()));
            if let Some(id) = pick {
                if run.is_some() && initial.as_ref() != Some(&id) {
                    self.fail("The selected search source is unavailable.");
                    return;
                }
                self.select_run(id, run);
            }
            self.refresh_loop(generation).await;
        });
    }

    /// End the refresh loop (page unmounted).
    pub(in crate::app) fn stop(self) {
        if let Some(g) = self.generation.try_get_value() {
            self.generation.try_set_value(g + 1);
        }
    }

    async fn refresh_loop(self, generation: u64) {
        loop {
            let interval = self
                .snapshot
                .try_get_untracked()
                .flatten()
                .map(|s| {
                    poll_interval_ms(freshness(
                        s.doc.header.state,
                        s.doc.header.updated,
                        s.server_time,
                    ))
                })
                .unwrap_or(30_000);
            gloo_timers::future::TimeoutFuture::new(interval).await;
            if self.generation.try_get_value() != Some(generation) {
                return;
            }
            self.refresh(false).await;
        }
    }

    async fn load_sources(self) {
        let Some(origin) = self.origin() else { return };
        let result = async {
            let target = crate::transport::core::route_target::<SearchStatusSources>(
                &origin,
                &NoParameters {},
                &NoParameters {},
            )?;
            get_route(&target).await
        }
        .await;
        match result {
            Ok(list) => {
                let _ = self.sources.try_set(list.sources);
            }
            Err(error) => self.fail(format!("search sources: {error}")),
        }
        let _ = self.sources_loaded.try_set(true);
    }

    async fn load_definitions(self) {
        let Some(origin) = self.origin() else { return };
        let result = async {
            let target = crate::transport::core::route_target::<JobDefinitions>(
                &origin,
                &NoParameters {},
                &NoParameters {},
            )?;
            get_route(&target).await
        }
        .await;
        if let Ok(definitions) = result {
            let _ = self
                .search_job_available
                .try_set(definitions.iter().any(|d| d.id == SEARCH_JOB_DEFINITION));
        }
    }

    pub(in crate::app) fn select(self, id: String) {
        self.select_run(id, None);
    }

    fn select_run(self, id: String, run: Option<String>) {
        self.selected.set(Some(id.clone()));
        crate::workspace_route::update_search_url(Some(&id), run.as_deref());
        self.run.set(run);
        self.snapshot.set(None);
        self.questions.set(None);
        self.events.set(Vec::new());
        self.events_newest.set(None);
        self.error.set(None);
        self.notice.set(None);
        self.filter_kinds.set(Vec::new());
        self.filter_levels.set(Vec::new());
        self.filter_text.set(String::new());
        spawn_local(async move { self.refresh(true).await });
    }

    /// Show a past run (`None`: the newest snapshot).
    pub(in crate::app) fn view_run(self, run: Option<String>) {
        let source = self.selected.get_untracked();
        crate::workspace_route::update_search_url(source.as_deref(), run.as_deref());
        self.run.set(run);
        self.snapshot.set(None);
        self.questions.set(None);
        self.events.set(Vec::new());
        self.events_next_before.set(None);
        self.events_newest.set(None);
        spawn_local(async move { self.refresh(true).await });
    }

    /// Reload everything shown; `full` also resets the event list.
    pub(in crate::app) async fn refresh(self, full: bool) {
        let Some(Some(_)) = self.selected.try_get_untracked() else {
            return;
        };
        self.load_snapshot().await;
        self.load_questions().await;
        self.load_fittings().await;
        if full
            || self
                .events
                .try_get_untracked()
                .is_some_and(|e| e.is_empty())
        {
            self.reload_events_async().await;
        } else {
            self.tail_events().await;
        }
        self.load_jobs().await;
        self.load_sources().await;
    }

    async fn load_fittings(self) {
        let (Some(origin), Some(Some(id))) = (self.origin(), self.selected.try_get_untracked()) else {
            return;
        };
        let result = async {
            let target = crate::transport::core::route_target::<rozt_api_contracts::endpoints::FittingsList>(
                &origin,
                &NoParameters {},
                &rozt_api_contracts::endpoints::FittingListQuery { dataset: None, search: Some(id.clone()) },
            )?;
            get_route(&target).await.map_err(|e| e.to_string())
        }
        .await;
        if self.selected.try_get_untracked().flatten().as_deref() != Some(id.as_str()) {
            return;
        }
        // Fittings are optional: a failure leaves the question cards without view links.
        let fittings = result.map(|l| l.fittings).unwrap_or_default();
        if self.fittings.try_with_untracked(|current| *current != fittings) == Some(true) {
            let _ = self.fittings.try_set(fittings);
        }
    }

    async fn load_snapshot(self) {
        let (Some(origin), Some(Some(id))) = (self.origin(), self.selected.try_get_untracked())
        else {
            return;
        };
        let run = self.run.try_get_untracked().flatten();
        let result = async {
            let target = crate::transport::core::route_target::<SearchStatusSnapshot>(
                &origin,
                &source_path(&id),
                &SearchSnapshotQuery { run: run.clone() },
            )?;
            get_route(&target).await
        }
        .await;
        if self.selected.try_get_untracked().flatten().as_deref() != Some(id.as_str()) {
            return;
        }
        if self.run.try_get_untracked() != Some(run.clone()) {
            return;
        }
        match result {
            Ok(snapshot) => {
                if run.is_some() {
                    let doc = &snapshot.doc;
                    let mut questions = doc.questions.clone();
                    questions.sort_by(|a, b| b.priority.total_cmp(&a.priority));
                    let _ = self.questions.try_set(Some(QuestionQueue {
                        run_id: doc.header.run_id.clone(),
                        state: doc.header.state,
                        updated: doc.header.updated,
                        questions,
                        submitted: Vec::new(),
                        can_answer: false,
                    }));
                }
                let _ = self.snapshot.try_set(Some(snapshot));
                let _ = self.error.try_set(None);
            }
            Err(error) => self.fail(format!("status: {error}")),
        }
    }

    async fn load_questions(self) {
        // The inbox is for the latest run. A pinned run gets questions from its snapshot.
        if self.run.try_get_untracked() != Some(None) {
            return;
        }
        let (Some(origin), Some(Some(id))) = (self.origin(), self.selected.try_get_untracked())
        else {
            return;
        };
        let result = async {
            let target = crate::transport::core::route_target::<SearchStatusQuestions>(
                &origin,
                &source_path(&id),
                &NoParameters {},
            )?;
            get_route(&target).await
        }
        .await;
        if self.selected.try_get_untracked().flatten().as_deref() != Some(id.as_str()) {
            return;
        }
        if self.run.try_get_untracked() != Some(None) {
            return;
        }
        match result {
            Ok(queue) => {
                let _ = self.questions.try_set(Some(queue));
            }
            Err(error) => self.fail(format!("questions: {error}")),
        }
    }

    fn event_query(self, before: Option<u64>, after: Option<u64>) -> SearchEventsQuery {
        let join = |v: Vec<String>| (!v.is_empty()).then(|| v.join(","));
        let text = self.filter_text.get_untracked();
        SearchEventsQuery {
            before,
            after,
            limit: Some(EVENT_PAGE),
            level: join(self.filter_levels.get_untracked()),
            kind: join(self.filter_kinds.get_untracked()),
            run: self.run.get_untracked(),
            text: (!text.trim().is_empty()).then(|| text.trim().to_owned()),
        }
    }

    async fn fetch_events(self, query: SearchEventsQuery) -> Option<EventPage> {
        let (Some(origin), Some(Some(id))) = (self.origin(), self.selected.try_get_untracked())
        else {
            return None;
        };
        let result = async {
            let target = crate::transport::core::route_target::<SearchStatusEvents>(
                &origin,
                &source_path(&id),
                &query,
            )?;
            get_route(&target).await
        }
        .await;
        if self.selected.try_get_untracked().flatten().as_deref() != Some(id.as_str()) {
            return None;
        }
        if self.run.try_get_untracked() != Some(query.run) {
            return None;
        }
        match result {
            Ok(page) => Some(page),
            Err(error) => {
                self.fail(format!("event log: {error}"));
                None
            }
        }
    }

    fn apply_page_meta(self, page: &EventPage) {
        let _ = self.events_newest.try_set(page.newest_seq);
        let _ = self.event_kinds.try_set(page.kinds.clone());
        let _ = self.events_matching.try_set(page.matching);
    }

    async fn reload_events_async(self) {
        if let Some(page) = self.fetch_events(self.event_query(None, None)).await {
            self.apply_page_meta(&page);
            let _ = self.events_next_before.try_set(page.next_before);
            let _ = self.events.try_set(page.events);
        }
    }

    /// Re-query the event log with the current filter.
    pub(in crate::app) fn reload_events(self) {
        spawn_local(async move { self.reload_events_async().await });
    }

    pub(in crate::app) fn older_events(self) {
        let Some(before) = self.events_next_before.get_untracked() else {
            return;
        };
        spawn_local(async move {
            if let Some(page) = self
                .fetch_events(self.event_query(Some(before), None))
                .await
            {
                let _ = self.events_next_before.try_set(page.next_before);
                self.events.update(|events| events.extend(page.events));
            }
        });
    }

    async fn tail_events(self) {
        let newest = self
            .events
            .try_get_untracked()
            .and_then(|e| e.first().map(|e| e.seq));
        let Some(page) = self.fetch_events(self.event_query(None, newest)).await else {
            return;
        };
        self.apply_page_meta(&page);
        if !page.events.is_empty() {
            self.events.update(|events| {
                let mut merged = page.events;
                merged.append(events);
                *events = merged;
            });
        }
    }

    async fn load_jobs(self) {
        let (Some(origin), Some(Some(id))) = (self.origin(), self.selected.try_get_untracked())
        else {
            return;
        };
        if !self.search_job_available.get_untracked() {
            return;
        }
        let result = async {
            let target = crate::transport::core::route_target::<ListJobs>(
                &origin,
                &NoParameters {},
                &NoParameters {},
            )?;
            get_route(&target).await
        }
        .await;
        if let Ok(jobs) = result {
            let input = format!("search:{id}");
            let mut mine: Vec<JobSummary> = jobs
                .into_iter()
                .filter(|j| j.definition_id == SEARCH_JOB_DEFINITION && j.input_dataset.0 == input)
                .collect();
            mine.sort_by(|a, b| b.submitted_at_ms.cmp(&a.submitted_at_ms));
            let _ = self.jobs.try_set(mine);
        }
    }

    pub(in crate::app) fn answer(self, request: AnswerRequest, done: impl FnOnce() + 'static) {
        let (Some(origin), Some(id)) = (self.origin(), self.selected.get_untracked()) else {
            return;
        };
        self.busy.set(true);
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<SearchStatusAnswer>(
                    &origin,
                    &source_path(&id),
                    &NoParameters {},
                )?;
                post_route(&target, &request).await
            }
            .await;
            match result {
                Ok(receipt) => {
                    let _ = self.notice.try_set(Some(format!(
                        "Answer saved for {}. The search takes it into account when it next reads its decisions.",
                        receipt.decision.answers.unwrap_or_default()
                    )));
                    done();
                }
                Err(error) => self.fail(format!("answer: {error}")),
            }
            let _ = self.busy.try_set(false);
            self.load_questions().await;
        });
    }

    pub(in crate::app) fn withdraw(self, key: String) {
        let (Some(origin), Some(id)) = (self.origin(), self.selected.get_untracked()) else {
            return;
        };
        self.busy.set(true);
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<SearchStatusWithdraw>(
                    &origin,
                    &source_path(&id),
                    &NoParameters {},
                )?;
                post_route(
                    &target,
                    &WithdrawRequest {
                        key,
                        note: String::new(),
                    },
                )
                .await
            }
            .await;
            match result {
                Ok(_) => {
                    let _ = self.notice.try_set(Some("Answer withdrawn.".into()));
                }
                Err(error) => self.fail(format!("withdraw: {error}")),
            }
            let _ = self.busy.try_set(false);
            self.load_questions().await;
        });
    }

    /// Submit the external search job for the selected source.
    pub(in crate::app) fn start_run(self, args: Vec<String>) {
        let (Some(origin), Some(id)) = (self.origin(), self.selected.get_untracked()) else {
            return;
        };
        self.busy.set(true);
        spawn_local(async move {
            let payload = SearchJobPayload {
                source: id.clone(),
                args,
                run: None,
            };
            let result = async {
                let submission = JobSubmission {
                    definition_id: SEARCH_JOB_DEFINITION.into(),
                    input_dataset: DatasetId(format!("search:{id}")),
                    input_dataset_version: None,
                    payload: serde_json::to_value(&payload).map_err(|e| e.to_string())?,
                    output: JobOutputTarget::default(),
                };
                let target = crate::transport::core::route_target::<SubmitJob>(
                    &origin,
                    &NoParameters {},
                    &NoParameters {},
                )?;
                post_route(&target, &submission).await
            }
            .await;
            match result {
                Ok(job) => {
                    let _ = self
                        .notice
                        .try_set(Some(format!("Run submitted as job {}.", job.id)));
                }
                Err(error) => self.fail(format!("start run: {error}")),
            }
            let _ = self.busy.try_set(false);
            self.load_jobs().await;
        });
    }
}
