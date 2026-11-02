//! Typed user-defined lineage properties.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum LineagePropertyValue {
    Boolean(bool),
    Category(String),
    Number(f64),
    Text(String),
}
