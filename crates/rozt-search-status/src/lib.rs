//! Generic status of a long-running search job, shared by ROZT and the managers that write it.
//!
//! A search manager (for example the assembly manager in imaging_ulf_stitch/assembler) publishes a versioned status
//! document (`search-status/1`) plus an append-only event log into a catalog directory, and reads decisions that a
//! viewer drops into the catalog's decision inbox. Nothing here is specific to one kind of search: the manager fills
//! the graph, questions and metrics with its own IDs and labels, and a viewer renders the building blocks.
//!
//! Catalog layout read and written here:
//! ```text
//! <catalog>/status/latest.json                  newest snapshot
//! <catalog>/status/runs/<run_id>/snapshot.json  last snapshot of each run
//! <catalog>/status/events.jsonl                 append-only event log over all runs
//! <catalog>/decisions/inbox/<key>.json          decisions waiting for the manager (written by viewers)
//! <catalog>/decisions/ingested/<key>.json       inbox files after the manager ingested them
//! ```
//!
//! - [`status`]: the status document types;
//! - [`decision`]: decision entries and their catalog key;
//! - [`api`]: request/response types of the viewer's HTTP API;
//! - [`files`]: reading snapshots and events, writing decisions;
//! - `object_store` (feature `object-store`): the same for a catalog on S3 (OpenDAL);
//! - [`schema`]: JSON Schema of the document.

pub mod api;
pub mod canonical;
pub mod decision;
pub mod files;
#[cfg(feature = "object-store")]
pub mod object_store;
pub mod status;

pub use decision::{AuthorKind, Decision, Strength};
pub use status::*;

/// JSON Schema documents for the wire types. Object keys are sorted, so the text does not depend on
/// serde_json's `preserve_order` feature being unified into a build.
pub mod schema {
    use serde_json::{Map, Value};

    fn sorted(v: Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut entries: Vec<(String, Value)> = m.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(k, v)| (k, sorted(v)))
                        .collect::<Map<_, _>>(),
                )
            }
            Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
            other => other,
        }
    }

    /// JSON Schema of [`crate::StatusDoc`] (`search-status/1`).
    pub fn status_doc() -> Value {
        sorted(
            serde_json::to_value(schemars::schema_for!(crate::StatusDoc))
                .expect("schema serialises"),
        )
    }

    /// JSON Schema of [`crate::Decision`] (a decision inbox file).
    pub fn decision() -> Value {
        sorted(
            serde_json::to_value(schemars::schema_for!(crate::Decision))
                .expect("schema serialises"),
        )
    }
}
