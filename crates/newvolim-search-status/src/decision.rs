//! Decisions written by a viewer into a catalog's decision inbox.
//!
//! Wire-compatible with `asm-catalog::decision::Decision`. A decision is an immutable catalog entry; its key is
//! `sha256(canonical_json({"op": "decision", "op_version": "1", "code": "builtin", "inputs": {}, "params": <decision>}))`
//! so a writer can name the inbox file by the key the manager will give the entry, and later supersede or retract it.

use crate::canonical::{canonical_json, sha256_hex, CanonError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    /// A constraint: the search must obey it.
    Hard,
    /// A prior: weighted by `confidence`, may be overruled by strong evidence.
    Soft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    User,
    Llm,
    Auto,
}

/// Field order and the absence of `skip_serializing_if` matter: the key is computed from `serde_json::to_value` of
/// this struct, exactly as the manager does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Decision {
    /// What is decided, in a generic `kind:id` form.
    pub subject: String,
    /// e.g. `accept`, `reject`, `pick`, `comment`, `retract`.
    pub kind: String,
    /// Kind-specific value (an alternative ID, free text, ...).
    #[serde(default)]
    pub value: Value,
    pub author: String,
    pub author_kind: AuthorKind,
    /// Unix seconds.
    pub time: f64,
    /// 0..1
    pub confidence: f64,
    pub strength: Strength,
    /// Key of a decision this one replaces.
    #[serde(default)]
    pub supersedes: Option<String>,
    /// Question this answers, if any.
    #[serde(default)]
    pub answers: Option<String>,
    #[serde(default)]
    pub note: String,
}

pub const OP_DECISION: &str = "decision";
/// Kind of a decision that only withdraws the one it supersedes.
pub const RETRACT: &str = "retract";

#[derive(Debug)]
pub enum DecisionError {
    Invalid(String),
    Canon(CanonError),
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecisionError::Invalid(s) => f.write_str(s),
            DecisionError::Canon(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DecisionError {}

impl Decision {
    pub fn validate(&self) -> Result<(), DecisionError> {
        if !(0.0..=1.0).contains(&self.confidence) {
            return Err(DecisionError::Invalid(format!(
                "decision confidence {} outside 0..1",
                self.confidence
            )));
        }
        if self.subject.is_empty() || self.kind.is_empty() || self.author.is_empty() {
            return Err(DecisionError::Invalid(
                "decision needs subject, kind and author".into(),
            ));
        }
        if !self.time.is_finite() {
            return Err(DecisionError::Invalid(
                "decision time must be finite".into(),
            ));
        }
        Ok(())
    }

    /// The catalog key the manager gives this decision when it ingests it.
    pub fn key(&self) -> Result<String, DecisionError> {
        self.validate()?;
        let params =
            serde_json::to_value(self).map_err(|e| DecisionError::Invalid(e.to_string()))?;
        let v = json!({"op": OP_DECISION, "op_version": "1", "code": "builtin", "inputs": {}, "params": params});
        Ok(sha256_hex(
            canonical_json(&v).map_err(DecisionError::Canon)?.as_bytes(),
        ))
    }
}
