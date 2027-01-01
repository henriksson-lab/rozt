//! The status document, schema `search-status/1`.
//!
//! Wire-compatible with `asm-catalog::status` (the assembly manager's writer): same field names, same enum spellings,
//! same defaults. Unknown fields are ignored on read, so a newer writer that adds optional fields stays readable.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Schema identifier written into [`StatusDoc::schema`].
pub const SCHEMA: &str = "search-status/1";
/// Major version a reader of this crate understands (`search-status/<major>`).
pub const SCHEMA_MAJOR: u32 = 1;

/// The schema major version of a `schema` string, if it is a `search-status/<n>` string.
pub fn schema_major(schema: &str) -> Option<u32> {
    schema
        .strip_prefix("search-status/")?
        .split('.')
        .next()?
        .parse()
        .ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Starting,
    Running,
    /// Up, nothing to do, watching for decisions.
    IdleWaitingForInput,
    Finished,
    /// Stopped with open questions that evidence cannot move.
    Parked,
    Failed,
}

impl RunState {
    /// True while a manager process is (supposed to be) alive and may still write.
    pub fn is_live(self) -> bool {
        matches!(
            self,
            RunState::Starting | RunState::Running | RunState::IdleWaitingForInput
        )
    }

    /// Short human label.
    pub fn label(self) -> &'static str {
        match self {
            RunState::Starting => "starting",
            RunState::Running => "running",
            RunState::IdleWaitingForInput => "waiting for input",
            RunState::Finished => "finished",
            RunState::Parked => "parked: needs decisions",
            RunState::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunRecord {
    pub run_id: String,
    pub started: f64,
    #[serde(default)]
    pub ended: Option<f64>,
    pub state: RunState,
    #[serde(default)]
    pub stop_reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Header {
    pub title: String,
    /// What the job works on (e.g. a specimen ID).
    pub subject: String,
    pub run_id: String,
    pub state: RunState,
    #[serde(default)]
    pub stop_reason: String,
    /// Unix seconds.
    pub started: f64,
    /// Unix seconds of the last snapshot.
    pub updated: f64,
    #[serde(default)]
    pub history: Vec<RunRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskCounts {
    pub pending: u64,
    pub leased: u64,
    pub done: u64,
    pub failed: u64,
    pub reissued: u64,
    /// Requests answered from the catalog without running anything.
    pub cached: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Resources {
    pub workers_live: u64,
    pub workers_requested: u64,
    pub workers_queued: u64,
    pub tasks: TaskCounts,
    /// Compute used, seconds.
    pub compute_s: f64,
    #[serde(default)]
    pub budget_s: Option<f64>,
    /// cached / (cached + done + failed)
    pub cache_hit_rate: f64,
}

/// A time series for a small chart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Metric {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub unit: String,
    /// (unix seconds, value)
    pub points: Vec<(f64, f64)>,
}

/// Generic states of a graph element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ElementState {
    SettledByEvidence,
    SettledByUser,
    AlternativesOpen,
    NoEvidence,
    Conflicting,
    Pending,
}

impl ElementState {
    pub const ALL: [ElementState; 6] = [
        ElementState::SettledByEvidence,
        ElementState::SettledByUser,
        ElementState::AlternativesOpen,
        ElementState::Conflicting,
        ElementState::NoEvidence,
        ElementState::Pending,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ElementState::SettledByEvidence => "settled by evidence",
            ElementState::SettledByUser => "settled by user",
            ElementState::AlternativesOpen => "alternatives open",
            ElementState::NoEvidence => "no evidence",
            ElementState::Conflicting => "conflicting",
            ElementState::Pending => "pending",
        }
    }

    /// Stable CSS-friendly slug.
    pub fn slug(self) -> &'static str {
        match self {
            ElementState::SettledByEvidence => "settled_by_evidence",
            ElementState::SettledByUser => "settled_by_user",
            ElementState::AlternativesOpen => "alternatives_open",
            ElementState::NoEvidence => "no_evidence",
            ElementState::Conflicting => "conflicting",
            ElementState::Pending => "pending",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    /// Layout hint: nodes of the same group are drawn together (e.g. a layer index).
    #[serde(default)]
    pub group: Option<String>,
    pub state: ElementState,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub attrs: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphEdge {
    pub id: String,
    pub a: String,
    pub b: String,
    /// Free-form kind; the viewer styles kinds differently (e.g. "contact", "junction").
    pub kind: String,
    pub state: ElementState,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub attrs: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvidenceGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStatus {
    Open,
    SelfResolved,
    Answered,
    Parked,
}

impl QuestionStatus {
    pub fn label(self) -> &'static str {
        match self {
            QuestionStatus::Open => "open",
            QuestionStatus::SelfResolved => "resolved by evidence",
            QuestionStatus::Answered => "answered",
            QuestionStatus::Parked => "parked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Alternative {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Question {
    pub id: String,
    pub priority: f64,
    pub status: QuestionStatus,
    pub title: String,
    /// Graph element(s) the question is about, in the decision `subject` form (`kind:id`).
    #[serde(default)]
    pub subjects: Vec<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub alternatives: Vec<Alternative>,
    /// What was tried since it was raised.
    #[serde(default)]
    pub tried: Vec<String>,
    /// Link to a prepared viewer (e.g. a ROZT shared view URL or `?sharedView=sv_...`).
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, Value>,
}

/// The current best result (e.g. a manifest with per-piece placements a viewer can show).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BestResult {
    pub label: String,
    /// Catalog key of the result entry.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub score: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    pub seq: u64,
    /// Unix seconds.
    pub t: f64,
    pub run_id: String,
    /// info / warn / error
    pub level: String,
    /// e.g. task_done, cache_hit, settled, question_raised, question_withdrawn, decision, run_state
    pub kind: String,
    #[serde(default)]
    pub subject: String,
    pub message: String,
    #[serde(default)]
    pub data: Value,
}

/// One status snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatusDoc {
    /// `search-status/1`.
    pub schema: String,
    pub header: Header,
    pub resources: Resources,
    #[serde(default)]
    pub metrics: Vec<Metric>,
    #[serde(default)]
    pub graph: EvidenceGraph,
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub best: Option<BestResult>,
    /// The newest events (the full log is `events.jsonl`).
    #[serde(default)]
    pub recent_events: Vec<Event>,
}

impl StatusDoc {
    /// Rejects documents of an unknown major version.
    pub fn check_schema(&self) -> Result<(), String> {
        match schema_major(&self.schema) {
            Some(SCHEMA_MAJOR) => Ok(()),
            _ => Err(format!(
                "unsupported status schema {:?} (this reader understands {SCHEMA})",
                self.schema
            )),
        }
    }
}
