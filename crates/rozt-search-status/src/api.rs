//! Request and response types of a viewer's HTTP API over a status source.

use crate::decision::{AuthorKind, Decision, Strength, RETRACT};
use crate::status::{Event, Question, RunState, StatusDoc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A registered status source as listed by the viewer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceSummary {
    pub id: String,
    pub label: String,
    /// False when no snapshot has been written yet.
    pub has_status: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub state: Option<RunState>,
    #[serde(default)]
    pub updated: Option<f64>,
    #[serde(default)]
    pub open_questions: u64,
    /// The decision inbox exists and the caller may write to it.
    pub can_answer: bool,
    /// Error reading the snapshot, if any.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceList {
    pub sources: Vec<SourceSummary>,
}

/// Register a status source (a catalog directory or its `status/` directory under an allowed root).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterSourceRequest {
    /// Short ID: letters, digits, `-`, `_`, `.`.
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub path: String,
}

/// A snapshot plus what the viewer knows about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotResponse {
    pub source: SourceSummary,
    pub doc: StatusDoc,
    /// Modification time of the snapshot file (unix seconds); the viewer compares it with `doc.header.updated` and
    /// the clock to tell a live manager from a stale snapshot.
    pub file_mtime: f64,
    /// Server clock (unix seconds) when this was read.
    pub server_time: f64,
}

/// Query of the event log. Pages go backwards in time from `before` (exclusive); `after` (exclusive) returns only
/// newer events, for live tailing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventQuery {
    #[serde(default)]
    pub before: Option<u64>,
    #[serde(default)]
    pub after: Option<u64>,
    #[serde(default)]
    pub limit: Option<u32>,
    /// Comma-separated levels to keep (info, warn, error).
    #[serde(default)]
    pub level: Option<String>,
    /// Comma-separated kinds to keep.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    /// Case-insensitive substring of subject or message.
    #[serde(default)]
    pub text: Option<String>,
}

pub const DEFAULT_EVENT_PAGE: u32 = 200;
pub const MAX_EVENT_PAGE: u32 = 2000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KindCount {
    pub kind: String,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventPage {
    /// Newest first.
    pub events: Vec<Event>,
    /// Pass as `before` to get the next (older) page; absent at the start of the log.
    #[serde(default)]
    pub next_before: Option<u64>,
    /// Highest sequence number in the whole log (for `after` tailing).
    #[serde(default)]
    pub newest_seq: Option<u64>,
    /// Events matching the filter, in the part of the log that was read.
    pub matching: u64,
    /// Event kinds in the log with counts (unfiltered), for filter controls.
    pub kinds: Vec<KindCount>,
    /// Lines that could not be parsed (skipped).
    pub skipped_lines: u64,
    /// Only the tail of a very large log was read.
    pub truncated: bool,
}

/// An answer the viewer has written into the decision inbox.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubmittedDecision {
    pub key: String,
    pub decision: Decision,
    /// The manager has ingested it (moved to `decisions/ingested/`).
    pub ingested: bool,
    /// A later retract entry names this one.
    #[serde(default)]
    pub withdrawn: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuestionQueue {
    pub run_id: String,
    pub state: RunState,
    pub updated: f64,
    /// Highest priority first.
    pub questions: Vec<Question>,
    /// Decisions in the inbox or ingested that answer a question, newest first.
    pub submitted: Vec<SubmittedDecision>,
    pub can_answer: bool,
}

/// What the user chose.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnswerAction {
    /// One of the question's alternatives.
    Pick { alternative: String },
    /// The proposal is right.
    Accept,
    /// The proposal is wrong.
    Reject,
    /// Free text only (a soft note for the search and for people).
    Text { text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnswerRequest {
    pub question_id: String,
    pub action: AnswerAction,
    /// Which of the question's subjects is decided; defaults to the first.
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub note: String,
    /// 0..1, default 1 for pick/accept/reject and 0.5 for text.
    #[serde(default)]
    pub confidence: Option<f64>,
    /// Default hard for pick/accept/reject, soft for text.
    #[serde(default)]
    pub strength: Option<Strength>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WithdrawRequest {
    /// Key of the decision to withdraw.
    pub key: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionReceipt {
    pub key: String,
    pub decision: Decision,
    /// File name inside `decisions/inbox/`.
    pub inbox_file: String,
}

/// Build the decision for an answer. `question` is the question as currently published.
pub fn decision_from_answer(
    question: &Question,
    req: &AnswerRequest,
    author: &str,
    time: f64,
) -> Result<Decision, String> {
    if req.question_id != question.id {
        return Err("answer names a different question".into());
    }
    let subject = match &req.subject {
        Some(s) if question.subjects.iter().any(|x| x == s) => s.clone(),
        Some(s) => {
            return Err(format!(
                "{s:?} is not a subject of question {}",
                question.id
            ))
        }
        None => question
            .subjects
            .first()
            .cloned()
            .unwrap_or_else(|| format!("question:{}", question.id)),
    };
    let (kind, value, default_conf, default_strength) = match &req.action {
        AnswerAction::Pick { alternative } => {
            let alt = question
                .alternatives
                .iter()
                .find(|a| &a.id == alternative)
                .ok_or_else(|| {
                    format!(
                        "question {} has no alternative {alternative:?}",
                        question.id
                    )
                })?;
            ("pick", json!(alt.id), 1.0, Strength::Hard)
        }
        AnswerAction::Accept => ("accept", Value::Null, 1.0, Strength::Hard),
        AnswerAction::Reject => ("reject", Value::Null, 1.0, Strength::Hard),
        AnswerAction::Text { text } => {
            if text.trim().is_empty() {
                return Err("free-text answer is empty".into());
            }
            ("comment", json!(text), 0.5, Strength::Soft)
        }
    };
    let d = Decision {
        subject,
        kind: kind.into(),
        value,
        author: author.into(),
        author_kind: AuthorKind::User,
        time,
        confidence: req.confidence.unwrap_or(default_conf),
        strength: req.strength.unwrap_or(default_strength),
        supersedes: None,
        answers: Some(question.id.clone()),
        note: req.note.clone(),
    };
    d.validate().map_err(|e| e.to_string())?;
    Ok(d)
}

/// A retract entry for `old` (key `old_key`), as `asm-catalog::decision::retract` builds it.
pub fn retract_decision(
    old: &Decision,
    old_key: &str,
    author: &str,
    time: f64,
    note: &str,
) -> Decision {
    Decision {
        kind: RETRACT.into(),
        value: Value::Null,
        author: author.into(),
        author_kind: AuthorKind::User,
        time,
        confidence: 1.0,
        strength: Strength::Soft,
        supersedes: Some(old_key.into()),
        answers: None,
        note: note.into(),
        ..old.clone()
    }
}

/// Payload of the generic "external search" job: run the server-configured search executable on the catalog of a
/// registered status source. The executable is configured on the server, never taken from the request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchJobPayload {
    /// ID of the registered status source; its catalog directory is the job's input.
    pub source: String,
    /// Command-line arguments. `{catalog}`, `{status}`, `{run}` and `{job}` are replaced by the catalog directory,
    /// its status directory, the run ID and the job directory.
    #[serde(default)]
    pub args: Vec<String>,
    /// Run ID passed to the manager (`ROZT_SEARCH_RUN_ID`); default `rozt-<job id>`.
    #[serde(default)]
    pub run: Option<String>,
}

pub const SEARCH_JOB_MAX_ARGS: usize = 256;

impl SearchJobPayload {
    /// Resolve the same run in the background runner and the viewer.
    pub fn run_id(&self, job_id: &str) -> String {
        self.run.clone().unwrap_or_else(|| format!("rozt-{job_id}"))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.source.is_empty() {
            return Err("search job needs a status source".into());
        }
        if self.args.len() > SEARCH_JOB_MAX_ARGS
            || self.args.iter().any(|a| a.len() > 4096 || a.contains('\0'))
        {
            return Err("search job arguments are too long or contain NUL".into());
        }
        if let Some(run) = &self.run {
            crate::files::check_name(run).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The arguments with placeholders replaced.
    pub fn expand_args(&self, catalog: &str, status: &str, run: &str, job: &str) -> Vec<String> {
        self.args
            .iter()
            .map(|a| {
                a.replace("{catalog}", catalog)
                    .replace("{status}", status)
                    .replace("{run}", run)
                    .replace("{job}", job)
            })
            .collect()
    }
}
