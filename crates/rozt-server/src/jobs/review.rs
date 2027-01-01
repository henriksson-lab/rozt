//! Durable server-only records for prepared batch results awaiting a user's decision.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const SAM_REVIEW_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SamJobReview {
    pub schema_version: u32,
    pub job_id: String,
    pub result_name: String,
    pub label_staging: PathBuf,
    pub label_destination: PathBuf,
    pub label_lock: PathBuf,
    pub table_staging: PathBuf,
    pub table_destination: PathBuf,
    pub object_count: u64,
}
