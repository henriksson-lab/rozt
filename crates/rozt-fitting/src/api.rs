//! Request and response types of the viewer's HTTP API over fittings.
//!
//! ```text
//! GET    /v1/fittings[?dataset=D&search=S]                  FittingList (summaries)
//! GET    /v1/fittings/{id}[?revision=N]                     Fitting (newest, or a retained revision)
//! PUT    /v1/fittings/{id}[?expectedRevision=N]             body Fitting           -> WriteReceipt
//! GET    /v1/fittings/{id}/arrangements[?author=user]       ArrangementList
//! PUT    /v1/fittings/{id}/arrangements/{arrangement}[?expectedRevision=N]  body Arrangement -> WriteReceipt
//! DELETE /v1/fittings/{id}/arrangements/{arrangement}       -> WriteReceipt
//! PUT    /v1/fittings/{id}/link-sets/{linkSet}[?expectedRevision=N]         body LinkSet     -> WriteReceipt
//! DELETE /v1/fittings/{id}/link-sets/{linkSet}              -> WriteReceipt
//! ```

use crate::{Arrangement, Author, QuestionLink, SearchRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArrangementSummary {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub author: Author,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LinkSetSummary {
    pub id: String,
    pub label: String,
    pub links: usize,
}

/// What a viewer lists before loading a whole fitting.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FittingSummary {
    pub id: String,
    pub title: String,
    pub revision: u64,
    pub updated_at_ms: u64,
    /// Distinct member dataset IDs, sorted.
    pub datasets: Vec<String>,
    pub members: usize,
    pub arrangements: Vec<ArrangementSummary>,
    pub link_sets: Vec<LinkSetSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<QuestionLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FittingList {
    pub fittings: Vec<FittingSummary>,
}

/// Result of a write: the fitting's new revision.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WriteReceipt {
    pub id: String,
    pub revision: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArrangementList {
    pub fitting: String,
    pub revision: u64,
    pub arrangements: Vec<Arrangement>,
}
