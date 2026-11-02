use newvolim_protocol::{PlateDetail, PlateListEntry};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PlateRecord {
    pub(crate) summary: PlateListEntry,
    pub(crate) directory: PathBuf,
    pub(crate) metadata: serde_json::Value,
    #[serde(skip, default)]
    pub(crate) detail: Option<PlateDetail>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct PlateCatalog {
    pub(crate) records: Vec<PlateRecord>,
}
