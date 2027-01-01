//! Pure catalog ownership and projection.
//!
//! The DOM consumes [`CatalogProjection`] rows; it never reconstructs directory or overlay
//! relationships. Keeping this module native makes hierarchy, filtering and expansion invariants
//! cheap to test without a browser.

use newvolim_protocol::ImageMetadataPropertyExt;
use std::collections::{HashMap, HashSet};

use newvolim_protocol::{CanonicalDatasetId, DatasetRecord};
use newvolim_protocol::{
    CatalogSource, CatalogSourceCapabilities, CatalogSourceKind, DatasetList, DatasetListEntry,
    ImageMetadataKeySummary, ImageMetadataProperty, PlateListEntry,
};

/// Stable identity issued by one catalog source. Display names and logical paths cannot be used
/// as keys because both may change and different sources may expose the same name.
#[derive(
    Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogDatasetKey {
    pub source_id: String,
    pub dataset_id: CanonicalDatasetId,
}

impl CatalogDatasetKey {
    pub fn from_entry(entry: &DatasetListEntry) -> Self {
        Self {
            source_id: entry.source_id.clone(),
            dataset_id: entry.dataset_id.clone(),
        }
    }

    pub fn route_token(&self) -> String {
        format!("{}::{}", self.source_id, self.dataset_id.as_str())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogStore {
    pub partial: bool,
    pub hydration_in_flight: bool,
    pub records: Vec<DatasetRecord>,
    pub sources: Vec<CatalogSource>,
    pub entries: Vec<DatasetListEntry>,
    pub metadata_keys: Vec<ImageMetadataKeySummary>,
    pub plates: Vec<PlateListEntry>,
    pub revision: u64,
    record_index: HashMap<CatalogDatasetKey, usize>,
    entry_index: HashMap<CatalogDatasetKey, usize>,
    route_index: HashMap<String, CatalogDatasetKey>,
    ambiguous_routes: HashSet<String>,
}

impl CatalogStore {
    pub fn clear(&mut self) {
        self.partial = false;
        self.hydration_in_flight = false;
        self.records.clear();
        self.sources.clear();
        self.entries.clear();
        self.metadata_keys.clear();
        self.plates.clear();
        self.record_index.clear();
        self.entry_index.clear();
        self.route_index.clear();
        self.ambiguous_routes.clear();
        self.revision = 0;
    }

    pub fn apply_list(&mut self, list: DatasetList) {
        self.partial = list.partial;
        self.hydration_in_flight = false;
        let records = list.records;
        let mut sources = list.sources;
        if sources.is_empty() {
            sources.push(CatalogSource {
                id: "datasets".into(),
                display_name: "Datasets".into(),
                kind: CatalogSourceKind::Local,
                capabilities: CatalogSourceCapabilities {
                    refresh: true,
                    write_metadata: true,
                    organize: false,
                },
                error: None,
            });
        }
        let entries = list.entries;

        self.sources = sources;
        self.records = records;
        self.entries = entries;
        self.metadata_keys = list.metadata_keys;
        self.plates = list.plates;
        self.revision = list.catalog_revision;
        self.rebuild_indexes();
    }

    fn rebuild_indexes(&mut self) {
        self.record_index = self
            .records
            .iter()
            .enumerate()
            .map(|(index, record)| {
                (
                    CatalogDatasetKey {
                        source_id: record.source_id.clone(),
                        dataset_id: record.id.clone(),
                    },
                    index,
                )
            })
            .collect();
        self.entry_index = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (CatalogDatasetKey::from_entry(entry), index))
            .collect();
        self.route_index.clear();
        self.ambiguous_routes.clear();
        let mut routes = Vec::with_capacity(self.records.len() * 2 + self.entries.len());
        for record in &self.records {
            let key = CatalogDatasetKey {
                source_id: record.source_id.clone(),
                dataset_id: record.id.clone(),
            };
            routes.push((record.id.as_str().to_owned(), key.clone()));
            routes.push((key.route_token(), key));
        }
        routes.extend(
            self.entries
                .iter()
                .map(|entry| (entry.name.clone(), CatalogDatasetKey::from_entry(entry))),
        );
        let mut insert_route = |route: String, key: CatalogDatasetKey| {
            if self.ambiguous_routes.contains(&route) {
                return;
            }
            if self
                .route_index
                .get(&route)
                .is_some_and(|existing| existing != &key)
            {
                self.route_index.remove(&route);
                self.ambiguous_routes.insert(route);
            } else {
                self.route_index.insert(route, key);
            }
        };
        for (route, key) in routes {
            insert_route(route, key);
        }
    }

    /// Resolve a route/display name once at the catalog boundary.  All workspace state thereafter
    /// uses the opaque ID and nonzero publication, never this mutable presentation string.
    pub fn record_for_route(&self, route_name: &str) -> Option<&DatasetRecord> {
        if !self.route_index.is_empty() || !self.records.is_empty() {
            return self
                .route_index
                .get(route_name)
                .and_then(|key| self.record(key));
        }
        let mut canonical = self
            .records
            .iter()
            .filter(|record| record.id.as_str() == route_name);
        if let Some(record) = canonical.next() {
            return canonical.next().is_none().then_some(record);
        }
        let mut matches = self.entries.iter().filter(|entry| entry.name == route_name);
        let entry = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        self.records
            .iter()
            .find(|record| record.id == entry.dataset_id)
    }

    pub fn key_for_route(&self, route_name: &str) -> Option<CatalogDatasetKey> {
        if let Some(key) = self.route_index.get(route_name) {
            return Some(key.clone());
        }
        if self.ambiguous_routes.contains(route_name) {
            return None;
        }
        if let Some((source_id, dataset_id)) = route_name.split_once("::") {
            return self
                .entries
                .iter()
                .find(|entry| {
                    entry.source_id == source_id && entry.dataset_id.as_str() == dataset_id
                })
                .map(CatalogDatasetKey::from_entry);
        }
        let record = self.record_for_route(route_name)?;
        Some(CatalogDatasetKey {
            source_id: record.source_id.clone(),
            dataset_id: record.id.clone(),
        })
    }

    pub fn entry(&self, key: &CatalogDatasetKey) -> Option<&DatasetListEntry> {
        if let Some(index) = self.entry_index.get(key) {
            return self.entries.get(*index);
        }
        self.entries
            .iter()
            .find(|entry| entry.source_id == key.source_id && entry.dataset_id == key.dataset_id)
    }

    pub fn record(&self, key: &CatalogDatasetKey) -> Option<&DatasetRecord> {
        if let Some(index) = self.record_index.get(key) {
            return self.records.get(*index);
        }
        self.records
            .iter()
            .find(|record| record.source_id == key.source_id && record.id == key.dataset_id)
    }

    pub fn route_name(&self, key: &CatalogDatasetKey) -> Option<String> {
        self.entry(key).map(|entry| entry.name.clone())
    }

    pub fn source(&self, id: &str) -> Option<&CatalogSource> {
        self.sources.iter().find(|source| source.id == id)
    }

    pub fn source_entries(&self, id: &str) -> Vec<DatasetListEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.source_id == id)
            .cloned()
            .collect()
    }

    pub fn descendant_images(&self, source: &str, folder: &str) -> Vec<CatalogDatasetKey> {
        let prefix = format!("{folder}/");
        self.entries
            .iter()
            .filter(|entry| {
                entry.source_id == source
                    && entry.overlay_of.is_none()
                    && entry.path.join("/").starts_with(&prefix)
            })
            .map(CatalogDatasetKey::from_entry)
            .collect()
    }

    pub fn available_folder_paths(&self) -> HashMap<String, HashSet<String>> {
        let mut available = HashMap::<String, HashSet<String>>::new();
        for entry in &self.entries {
            let folders = &entry.path[..entry.path.len().saturating_sub(1)];
            let paths = available.entry(entry.source_id.clone()).or_default();
            for depth in 0..folders.len() {
                paths.insert(folders[..=depth].join("/"));
            }
        }
        available
    }

    pub fn project(
        &self,
        source: &str,
        query: &CatalogQuery,
        tree: &CatalogTreeState,
        physical_directories: &[Vec<String>],
    ) -> CatalogProjection {
        CatalogIndex::new(
            source,
            self.entries
                .iter()
                .filter(|entry| entry.source_id == source)
                .cloned(),
            self.plates
                .iter()
                .filter(|plate| plate.source_id == source)
                .cloned(),
        )
        .project(query, tree, physical_directories)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetadataOperator {
    Present,
    Absent,
    Equals,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataPredicate {
    pub key: String,
    pub operator: MetadataOperator,
    pub value: String,
}

impl MetadataPredicate {
    pub fn label(&self) -> String {
        match self.operator {
            MetadataOperator::Equals => format!("{} = {}", self.key, self.value),
            MetadataOperator::Absent => format!("{} is absent", self.key),
            MetadataOperator::Present => format!("{} is present", self.key),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CatalogQuery {
    pub search: String,
    pub metadata: Vec<MetadataPredicate>,
}

impl CatalogQuery {
    pub fn filtering(&self) -> bool {
        !self.search.trim().is_empty() || !self.metadata.is_empty()
    }

    fn matches(&self, entry: &DatasetListEntry) -> bool {
        let search = self.search.trim().to_ascii_lowercase();
        (search.is_empty()
            || entry.name.to_ascii_lowercase().contains(&search)
            || entry.path.join("/").to_ascii_lowercase().contains(&search))
            && self.metadata.iter().all(|filter| {
                if entry.overlay_of.is_some() {
                    return false;
                }
                let property = entry
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.properties.get(&filter.key));
                match filter.operator {
                    MetadataOperator::Absent => property.is_none(),
                    MetadataOperator::Present => property.is_some(),
                    MetadataOperator::Equals => property
                        .is_some_and(|property| metadata_property_equals(property, &filter.value)),
                }
            })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CatalogTreeState {
    pub expanded: HashSet<String>,
    pub filter_collapsed: HashSet<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum CatalogNodeId {
    Folder {
        source: String,
        path: String,
    },
    Dataset {
        source: String,
        dataset: CanonicalDatasetId,
    },
    FilteredOverlay {
        source: String,
        dataset: CanonicalDatasetId,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CatalogRowKind {
    Folder {
        name: String,
        path: String,
        open: bool,
        plate: Option<PlateListEntry>,
        descendant_plate_count: usize,
    },
    Image(DatasetListEntry),
    Overlay {
        entry: DatasetListEntry,
        image: CatalogNodeId,
    },
    FilteredOverlay {
        entry: DatasetListEntry,
        declared_image: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogRow {
    pub id: CatalogNodeId,
    pub parent: Option<CatalogNodeId>,
    pub depth: usize,
    pub kind: CatalogRowKind,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogProjection {
    pub rows: Vec<CatalogRow>,
    pub matching_images: Vec<CatalogDatasetKey>,
}

impl CatalogProjection {
    pub fn displayed_metadata_columns(&self, preferred: &HashSet<String>) -> Vec<String> {
        let mut columns = preferred
            .iter()
            .filter(|key| {
                self.rows.iter().any(|row| {
                    row_dataset(row)
                        .and_then(|entry| entry.metadata.as_ref())
                        .and_then(|metadata| metadata.properties.get(*key))
                        .is_some_and(metadata_property_has_display_value)
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        columns.sort();
        columns
    }
}

fn row_dataset(row: &CatalogRow) -> Option<&DatasetListEntry> {
    match &row.kind {
        CatalogRowKind::Image(entry)
        | CatalogRowKind::Overlay { entry, .. }
        | CatalogRowKind::FilteredOverlay { entry, .. } => Some(entry),
        CatalogRowKind::Folder { .. } => None,
    }
}

#[derive(Clone, Debug)]
pub struct CatalogIndex {
    source: String,
    entries: Vec<DatasetListEntry>,
    plates: Vec<PlateListEntry>,
}

impl CatalogIndex {
    pub fn new(
        source: &str,
        entries: impl IntoIterator<Item = DatasetListEntry>,
        plates: impl IntoIterator<Item = PlateListEntry>,
    ) -> Self {
        Self {
            source: source.into(),
            entries: entries.into_iter().collect(),
            plates: plates.into_iter().collect(),
        }
    }

    fn folder_id(&self, path: &[String]) -> CatalogNodeId {
        CatalogNodeId::Folder {
            source: self.source.clone(),
            path: path.join("/"),
        }
    }

    fn dataset_id(&self, dataset: &CanonicalDatasetId) -> CatalogNodeId {
        CatalogNodeId::Dataset {
            source: self.source.clone(),
            dataset: dataset.clone(),
        }
    }

    pub fn project(
        &self,
        query: &CatalogQuery,
        tree: &CatalogTreeState,
        physical_directories: &[Vec<String>],
    ) -> CatalogProjection {
        let filtering = query.filtering();
        let entries = self
            .entries
            .iter()
            .filter(|entry| query.matches(entry))
            .cloned()
            .collect::<Vec<_>>();
        let matching_images = entries
            .iter()
            .filter(|entry| entry.overlay_of.is_none())
            .map(CatalogDatasetKey::from_entry)
            .collect::<Vec<_>>();
        let mut overlays = HashMap::<String, Vec<DatasetListEntry>>::new();
        let mut images = Vec::new();
        for entry in entries {
            if let Some(parent) = entry.overlay_of.clone() {
                overlays.entry(parent).or_default().push(entry);
            } else {
                images.push(entry);
            }
        }
        for entries in overlays.values_mut() {
            entries.sort_by(|left, right| left.path.cmp(&right.path));
        }
        let present_images = images
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<HashSet<_>>();
        let mut directories = HashSet::<Vec<String>>::new();
        for entry in &images {
            let folders = &entry.path[..entry.path.len().saturating_sub(1)];
            for depth in 0..folders.len() {
                directories.insert(folders[..=depth].to_vec());
            }
        }
        if !filtering {
            directories.extend(
                physical_directories
                    .iter()
                    .filter(|path| !path.is_empty())
                    .cloned(),
            );
        }

        enum Item {
            Folder(Vec<String>),
            Image(DatasetListEntry),
        }
        let mut items = directories
            .into_iter()
            .map(Item::Folder)
            .chain(images.into_iter().map(Item::Image))
            .collect::<Vec<_>>();
        items.sort_by(|left, right| {
            let left_path = match left {
                Item::Folder(path) => path,
                Item::Image(entry) => &entry.path,
            };
            let right_path = match right {
                Item::Folder(path) => path,
                Item::Image(entry) => &entry.path,
            };
            left_path.cmp(right_path).then_with(|| {
                matches!(right, Item::Folder(_)).cmp(&matches!(left, Item::Folder(_)))
            })
        });

        let mut rows = Vec::new();
        for item in items {
            match item {
                Item::Folder(path) => {
                    let ancestors_open = if filtering {
                        (1..path.len())
                            .all(|depth| !tree.filter_collapsed.contains(&path[..depth].join("/")))
                    } else {
                        (1..path.len())
                            .all(|depth| tree.expanded.contains(&path[..depth].join("/")))
                    };
                    if !ancestors_open {
                        continue;
                    }
                    let id = self.folder_id(&path);
                    let parent = (path.len() > 1).then(|| self.folder_id(&path[..path.len() - 1]));
                    let path_key = path.join("/");
                    let open = if filtering {
                        !tree.filter_collapsed.contains(&path_key)
                    } else {
                        tree.expanded.contains(&path_key)
                    };
                    let plate = self.plates.iter().find(|plate| plate.path == path).cloned();
                    let descendant_plate_count = self
                        .plates
                        .iter()
                        .filter(|plate| plate.path.starts_with(&path))
                        .count();
                    rows.push(CatalogRow {
                        id,
                        parent,
                        depth: path.len().saturating_sub(1),
                        kind: CatalogRowKind::Folder {
                            name: path.last().cloned().unwrap_or_default(),
                            path: path_key,
                            open,
                            plate,
                            descendant_plate_count,
                        },
                    });
                }
                Item::Image(entry) => {
                    let folders = &entry.path[..entry.path.len().saturating_sub(1)];
                    let visible = if filtering {
                        (1..=folders.len()).all(|depth| {
                            !tree.filter_collapsed.contains(&folders[..depth].join("/"))
                        })
                    } else {
                        (1..=folders.len())
                            .all(|depth| tree.expanded.contains(&folders[..depth].join("/")))
                    };
                    if !visible {
                        continue;
                    }
                    let image_id = self.dataset_id(&entry.dataset_id);
                    let parent = (!folders.is_empty()).then(|| self.folder_id(folders));
                    let depth = folders.len();
                    let image_name = entry.name.clone();
                    rows.push(CatalogRow {
                        id: image_id.clone(),
                        parent,
                        depth,
                        kind: CatalogRowKind::Image(entry),
                    });
                    rows.extend(
                        overlays
                            .remove(&image_name)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|entry| CatalogRow {
                                id: CatalogNodeId::Dataset {
                                    source: self.source.clone(),
                                    dataset: entry.dataset_id.clone(),
                                },
                                parent: Some(image_id.clone()),
                                depth: depth + 1,
                                kind: CatalogRowKind::Overlay {
                                    entry,
                                    image: image_id.clone(),
                                },
                            }),
                    );
                }
            }
        }

        if filtering {
            let mut orphaned = overlays
                .into_iter()
                .filter(|(parent, _)| !present_images.contains(parent))
                .flat_map(|(parent, overlays)| {
                    overlays
                        .into_iter()
                        .map(move |entry| (parent.clone(), entry))
                })
                .collect::<Vec<_>>();
            orphaned.sort_by(|left, right| left.1.path.cmp(&right.1.path));
            rows.extend(
                orphaned
                    .into_iter()
                    .map(|(declared_image, entry)| CatalogRow {
                        id: CatalogNodeId::FilteredOverlay {
                            source: self.source.clone(),
                            dataset: entry.dataset_id.clone(),
                        },
                        parent: None,
                        depth: entry.path.len().saturating_sub(1),
                        kind: CatalogRowKind::FilteredOverlay {
                            entry,
                            declared_image,
                        },
                    }),
            );
        }

        CatalogProjection {
            rows,
            matching_images,
        }
    }
}

fn metadata_property_equals(property: &ImageMetadataProperty, candidate: &str) -> bool {
    property.matches_text(candidate)
}

fn metadata_property_has_display_value(property: &ImageMetadataProperty) -> bool {
    property.has_display_value()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, path: &[&str], overlay_of: Option<&str>) -> DatasetListEntry {
        DatasetListEntry {
            dataset_id: newvolim_protocol::CanonicalDatasetId::new(format!("ds_{name}")).unwrap(),
            name: name.into(),
            source_id: "test".into(),
            path: path.iter().map(|part| (*part).into()).collect(),
            absolute_path: None,
            overlay_of: overlay_of.map(str::to_owned),
            overlays: Vec::new(),
            metadata: None,
        }
    }

    fn store(entries: Vec<DatasetListEntry>) -> CatalogStore {
        CatalogStore {
            sources: vec![],
            entries,
            ..CatalogStore::default()
        }
    }

    #[test]
    fn collapsed_parent_hides_image_and_overlay() {
        let projection = store(vec![
            entry("image", &["tecan", "image"], None),
            entry("overlay", &["derived", "overlay"], Some("image")),
        ])
        .project(
            "test",
            &CatalogQuery::default(),
            &CatalogTreeState::default(),
            &[],
        );
        assert!(projection.rows.iter().any(|row| matches!(
            &row.kind,
            CatalogRowKind::Folder { path, open: false, .. } if path == "tecan"
        )));
        assert!(!projection.rows.iter().any(|row| matches!(
            &row.kind,
            CatalogRowKind::Overlay { entry, .. } if entry.name == "overlay"
        )));
    }

    #[test]
    fn overlay_has_explicit_image_parent() {
        let projection = store(vec![
            entry("image", &["tecan", "image"], None),
            entry("overlay", &["derived", "overlay"], Some("image")),
        ])
        .project(
            "test",
            &CatalogQuery::default(),
            &CatalogTreeState {
                expanded: HashSet::from(["tecan".into()]),
                filter_collapsed: HashSet::new(),
            },
            &[],
        );
        let overlay = projection
            .rows
            .iter()
            .find(|row| matches!(&row.kind, CatalogRowKind::Overlay { .. }))
            .unwrap();
        assert_eq!(
            overlay.parent,
            Some(CatalogNodeId::Dataset {
                source: "test".into(),
                dataset: CanonicalDatasetId::new("ds_image".into()).unwrap()
            })
        );
    }

    #[test]
    fn filtered_overlay_is_explicit_not_a_leftover_row() {
        let projection = store(vec![
            entry("image", &["images", "image"], None),
            entry(
                "matching-overlay",
                &["derived", "matching-overlay"],
                Some("image"),
            ),
        ])
        .project(
            "test",
            &CatalogQuery {
                search: "matching-overlay".into(),
                metadata: vec![],
            },
            &CatalogTreeState::default(),
            &[],
        );
        assert_eq!(projection.rows.len(), 1);
        assert!(matches!(
            &projection.rows[0].kind,
            CatalogRowKind::FilteredOverlay { declared_image, .. } if declared_image == "image"
        ));
    }
}
