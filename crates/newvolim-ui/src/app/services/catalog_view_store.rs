//! Persistent catalog presentation service state.
//!
//! Keeping these signals outside the page component prevents an in-flight refresh or a page/tab
//! round trip from silently replacing the user's source, selection, filters, or tree projection.

use crate::app::core::catalog_persistence::{
    saved_catalog_expanded_paths, saved_catalog_source, saved_metadata_columns,
};
use crate::catalog::{CatalogDatasetKey, MetadataPredicate};
use leptos::prelude::*;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(in crate::app) struct CatalogViewStore {
    pub(in crate::app) active_source: ReadSignal<Option<String>>,
    write_active_source: WriteSignal<Option<String>>,
    pub(in crate::app) selected: ReadSignal<HashSet<CatalogDatasetKey>>,
    write_selected: WriteSignal<HashSet<CatalogDatasetKey>>,
    pub(in crate::app) search: ReadSignal<String>,
    write_search: WriteSignal<String>,
    pub(in crate::app) filters: ReadSignal<Vec<MetadataPredicate>>,
    write_filters: WriteSignal<Vec<MetadataPredicate>>,
    pub(in crate::app) filter_key: ReadSignal<String>,
    write_filter_key: WriteSignal<String>,
    pub(in crate::app) filter_mode: ReadSignal<String>,
    write_filter_mode: WriteSignal<String>,
    pub(in crate::app) filter_value: ReadSignal<String>,
    write_filter_value: WriteSignal<String>,
    pub(in crate::app) visible_columns: ReadSignal<HashSet<String>>,
    write_visible_columns: WriteSignal<HashSet<String>>,
    pub(in crate::app) directories: ReadSignal<Vec<Vec<String>>>,
    write_directories: WriteSignal<Vec<Vec<String>>>,
    pub(in crate::app) filter_collapsed_paths: ReadSignal<HashMap<String, HashSet<String>>>,
    write_filter_collapsed_paths: WriteSignal<HashMap<String, HashSet<String>>>,
    pub(in crate::app) directories_loading: ReadSignal<bool>,
    write_directories_loading: WriteSignal<bool>,
    pub(in crate::app) expanded_paths: ReadSignal<HashMap<String, HashSet<String>>>,
    write_expanded_paths: WriteSignal<HashMap<String, HashSet<String>>>,
}

pub(in crate::app) enum CatalogViewCommand {
    SourceSelected(Option<String>),
    SelectionCleared,
    SelectionExtended(Vec<CatalogDatasetKey>),
    SelectionRemoved(Vec<CatalogDatasetKey>),
    DescendantsToggled {
        datasets: Vec<CatalogDatasetKey>,
        selected: bool,
    },
    DatasetToggled {
        dataset: CatalogDatasetKey,
        selected: bool,
    },
    SearchEntered(String),
    DraftFilterKeyChosen(String),
    DraftFilterModeChosen(String),
    DraftFilterValueEntered(String),
    FilterAdded(MetadataPredicate),
    FilterRemoved(usize),
    VisibleColumnToggled(String),
    DefaultColumnsChosen(HashSet<String>),
    DirectoriesLoading,
    DirectoriesLoadingFinished,
    DirectoriesLoaded(Vec<Vec<String>>),
    DirectoriesCleared,
    CollapsedPathToggled {
        source: String,
        path: String,
    },
    FolderToggled {
        source: String,
        path: String,
    },
    AncestorsExpanded {
        source: String,
        path: String,
    },
    ExpandedPathsReconciled(HashMap<String, HashSet<String>>),
}

impl CatalogViewStore {
    pub fn new() -> Self {
        let (active_source, write_active_source) = signal(saved_catalog_source());
        let (selected, write_selected) = signal(HashSet::new());
        let (search, write_search) = signal(String::new());
        let (filters, write_filters) = signal(Vec::new());
        let (filter_key, write_filter_key) = signal(String::new());
        let (filter_mode, write_filter_mode) = signal("has".to_owned());
        let (filter_value, write_filter_value) = signal(String::new());
        let (visible_columns, write_visible_columns) = signal(saved_metadata_columns());
        let (directories, write_directories) = signal(Vec::new());
        let (filter_collapsed_paths, write_filter_collapsed_paths) = signal(HashMap::new());
        let (directories_loading, write_directories_loading) = signal(false);
        let (expanded_paths, write_expanded_paths) = signal(saved_catalog_expanded_paths());
        Self {
            active_source,
            write_active_source,
            selected,
            write_selected,
            search,
            write_search,
            filters,
            write_filters,
            filter_key,
            write_filter_key,
            filter_mode,
            write_filter_mode,
            filter_value,
            write_filter_value,
            visible_columns,
            write_visible_columns,
            directories,
            write_directories,
            filter_collapsed_paths,
            write_filter_collapsed_paths,
            directories_loading,
            write_directories_loading,
            expanded_paths,
            write_expanded_paths,
        }
    }
    pub(in crate::app) fn apply(self, c: CatalogViewCommand) {
        match c {
            CatalogViewCommand::SourceSelected(v) => self.write_active_source.set(v),
            CatalogViewCommand::SelectionCleared => self.write_selected.set(HashSet::new()),
            CatalogViewCommand::SelectionExtended(v) => self.write_selected.update(|s| s.extend(v)),
            CatalogViewCommand::SelectionRemoved(v) => {
                let v = v.into_iter().collect::<HashSet<_>>();
                self.write_selected.update(|s| s.retain(|n| !v.contains(n)));
            }
            CatalogViewCommand::DescendantsToggled { datasets, selected } => {
                self.write_selected.update(|s| {
                    for dataset in datasets {
                        if selected {
                            s.insert(dataset);
                        } else {
                            s.remove(&dataset);
                        }
                    }
                })
            }
            CatalogViewCommand::DatasetToggled { dataset, selected } => {
                self.write_selected.update(|s| {
                    if selected {
                        let _ = s.insert(dataset);
                    } else {
                        let _ = s.remove(&dataset);
                    }
                })
            }
            CatalogViewCommand::SearchEntered(v) => self.write_search.set(v),
            CatalogViewCommand::DraftFilterKeyChosen(v) => self.write_filter_key.set(v),
            CatalogViewCommand::DraftFilterModeChosen(v) => self.write_filter_mode.set(v),
            CatalogViewCommand::DraftFilterValueEntered(v) => self.write_filter_value.set(v),
            CatalogViewCommand::FilterAdded(v) => {
                self.write_filters.update(|x| x.push(v));
                self.write_filter_key.set(String::new());
                self.write_filter_value.set(String::new());
            }
            CatalogViewCommand::FilterRemoved(i) => self.write_filters.update(|x| {
                if i < x.len() {
                    x.remove(i);
                }
            }),
            CatalogViewCommand::VisibleColumnToggled(k) => self.write_visible_columns.update(|x| {
                if !x.remove(&k) {
                    x.insert(k);
                }
            }),
            CatalogViewCommand::DefaultColumnsChosen(v) => self.write_visible_columns.set(v),
            CatalogViewCommand::DirectoriesLoading => self.write_directories_loading.set(true),
            CatalogViewCommand::DirectoriesLoadingFinished => {
                self.write_directories_loading.set(false)
            }
            CatalogViewCommand::DirectoriesLoaded(v) => {
                self.write_directories.set(v);
                self.write_directories_loading.set(false);
            }
            CatalogViewCommand::DirectoriesCleared => self.write_directories.set(Vec::new()),
            CatalogViewCommand::CollapsedPathToggled { source, path } => {
                self.write_filter_collapsed_paths.update(|sources| {
                    let paths = sources.entry(source).or_default();
                    if !paths.remove(&path) {
                        paths.insert(path);
                    }
                })
            }
            CatalogViewCommand::FolderToggled { source, path } => {
                self.write_expanded_paths.update(|sources| {
                    let paths = sources.entry(source).or_default();
                    if paths.remove(&path) {
                        let prefix = format!("{path}/");
                        paths.retain(|candidate| !candidate.starts_with(&prefix));
                    } else {
                        paths.insert(path);
                    }
                });
            }
            CatalogViewCommand::AncestorsExpanded { source, path } => {
                self.write_expanded_paths.update(|sources| {
                    let expanded = sources.entry(source).or_default();
                    let mut parts = Vec::new();
                    for part in path.split('/').filter(|part| !part.is_empty()) {
                        parts.push(part);
                        expanded.insert(parts.join("/"));
                    }
                });
            }
            CatalogViewCommand::ExpandedPathsReconciled(available) => {
                self.write_expanded_paths.update(|sources| {
                    sources.retain(|source, paths| {
                        let Some(valid) = available.get(source) else {
                            return false;
                        };
                        paths.retain(|path| valid.contains(path));
                        true
                    });
                });
            }
        }
    }
}
