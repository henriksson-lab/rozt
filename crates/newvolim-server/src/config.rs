//! Compatibility facade for the former server-level configuration module.
//!
//! Production code names the catalog owners directly. Test fixtures and downstream in-crate
//! callers may migrate independently without restoring catalog implementation to this facade.
#[cfg(test)]
pub(crate) use crate::catalog::{
    config::{CatalogSourceConfig, RegistryConfig},
    model::LiveCatalogSnapshot,
};
