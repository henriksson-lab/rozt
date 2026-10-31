//! Persistent presentation state for the catalog page.
//!
//! Keeping these signals outside the page component prevents an in-flight refresh or a page/tab
//! round trip from silently replacing the user's source, selection, filters, or tree projection.

use super::{saved_catalog_source, saved_metadata_columns};
use crate::catalog::MetadataPredicate;
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) struct CatalogViewStore {
    pub active_source: RwSignal<Option<String>>,
    pub selected: RwSignal<HashSet<String>>,
    pub search: RwSignal<String>,
    pub filters: RwSignal<Vec<MetadataPredicate>>,
    pub filter_key: RwSignal<String>,
    pub filter_mode: RwSignal<String>,
    pub filter_value: RwSignal<String>,
    pub visible_columns: RwSignal<HashSet<String>>,
    pub directories: RwSignal<Vec<Vec<String>>>,
    pub filter_collapsed_paths: RwSignal<HashMap<String, HashSet<String>>>,
    pub directories_loading: RwSignal<bool>,
}

impl CatalogViewStore {
    pub fn new() -> Self {
        Self {
            active_source: RwSignal::new(saved_catalog_source()),
            selected: RwSignal::new(HashSet::new()),
            search: RwSignal::new(String::new()),
            filters: RwSignal::new(Vec::new()),
            filter_key: RwSignal::new(String::new()),
            filter_mode: RwSignal::new("has".to_owned()),
            filter_value: RwSignal::new(String::new()),
            visible_columns: RwSignal::new(saved_metadata_columns()),
            directories: RwSignal::new(Vec::new()),
            filter_collapsed_paths: RwSignal::new(HashMap::new()),
            directories_loading: RwSignal::new(false),
        }
    }
}
