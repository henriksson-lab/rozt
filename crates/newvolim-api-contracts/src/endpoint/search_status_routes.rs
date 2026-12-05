// Route contracts of the search job status page (generic `search-status/1` documents published by
// external search managers). Included into `endpoints.rs`, whose imports it uses.

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchSourcePath {
    pub id: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchSnapshotQuery {
    /// A run from the header's history; the newest snapshot when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchEventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Comma-separated levels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// Comma-separated event kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl SearchEventsQuery {
    pub fn to_event_query(&self) -> newvolim_search_status::api::EventQuery {
        newvolim_search_status::api::EventQuery {
            before: self.before,
            after: self.after,
            limit: self.limit,
            level: self.level.clone(),
            kind: self.kind.clone(),
            run_id: self.run.clone(),
            text: self.text.clone(),
        }
    }
}

declare_route!(
    SEARCH_STATUS_SOURCES,
    SearchStatusSources,
    Get,
    "/v1/search-status",
    path_params = NoParameters,
    query = NoParameters,
    body = (),
    response = newvolim_search_status::api::SourceList,
    access = AccessClass::Read
);
declare_route!(
    SEARCH_STATUS_REGISTER,
    SearchStatusRegister,
    Post,
    "/v1/search-status",
    body = newvolim_search_status::api::RegisterSourceRequest,
    response = newvolim_search_status::api::SourceSummary,
    access = AccessClass::Jobs
);
declare_route!(
    SEARCH_STATUS_SNAPSHOT,
    SearchStatusSnapshot,
    Get,
    "/v1/search-status/{id}/snapshot",
    path_params = SearchSourcePath,
    query = SearchSnapshotQuery,
    body = (),
    response = newvolim_search_status::api::SnapshotResponse,
    access = AccessClass::Read
);
declare_route!(
    SEARCH_STATUS_EVENTS,
    SearchStatusEvents,
    Get,
    "/v1/search-status/{id}/events",
    path_params = SearchSourcePath,
    query = SearchEventsQuery,
    body = (),
    response = newvolim_search_status::api::EventPage,
    access = AccessClass::Read
);
declare_route!(
    SEARCH_STATUS_QUESTIONS,
    SearchStatusQuestions,
    Get,
    "/v1/search-status/{id}/questions",
    path_params = SearchSourcePath,
    query = NoParameters,
    body = (),
    response = newvolim_search_status::api::QuestionQueue,
    access = AccessClass::Read
);
declare_route!(
    SEARCH_STATUS_ANSWER,
    SearchStatusAnswer,
    Post,
    "/v1/search-status/{id}/answers",
    path_params = SearchSourcePath,
    query = NoParameters,
    body = newvolim_search_status::api::AnswerRequest,
    response = newvolim_search_status::api::DecisionReceipt,
    access = AccessClass::Write
);
declare_route!(
    SEARCH_STATUS_WITHDRAW,
    SearchStatusWithdraw,
    Post,
    "/v1/search-status/{id}/withdrawals",
    path_params = SearchSourcePath,
    query = NoParameters,
    body = newvolim_search_status::api::WithdrawRequest,
    response = newvolim_search_status::api::DecisionReceipt,
    access = AccessClass::Write
);
