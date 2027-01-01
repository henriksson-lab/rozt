use newvolim_protocol::ImageMetadataPropertyExt;
use std::{
    collections::HashMap,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use newvolim_protocol::{
    CollectionCategory, CollectionColorEncoding, CollectionColumn, CollectionColumnRole,
    CollectionColumnScope, CollectionColumnType, CollectionEmbeddingQuery, CollectionHistogram,
    CollectionHistogramGroup, CollectionHistogramRequest, CollectionId, CollectionManifest,
    CollectionRangePredicate, CollectionSource, CollectionSummary, EmbeddingId, EmbeddingPoint,
    EmbeddingSample, ImageMetadataProperty, ImageMetadataSchemaAccumulator, LocatedObject,
    ObjectLocator, ObjectRef,
};
use parquet::{
    file::reader::{FileReader, SerializedFileReader},
    record::Field,
};

use crate::scalar_predicates::{CompiledScalarPredicates, RangeOrder, ScalarRange};

#[derive(Clone, Debug)]
struct CollectionRecord {
    manifest_path: PathBuf,
    manifest: CollectionManifest,
}

/// Logical query boundary used by HTTP handlers and future dataset-local adapters. Physical
/// Parquet paths never enter the browser contract.
pub trait CollectionQueryEngine {
    fn histogram(
        &self,
        collection: &CollectionId,
        request: &CollectionHistogramRequest,
    ) -> Result<Option<CollectionHistogram>, String>;
    fn embedding(
        &self,
        collection: &CollectionId,
        request: &CollectionEmbeddingQuery,
    ) -> Result<Option<EmbeddingSample>, String>;
    fn lookup(
        &self,
        collection: &CollectionId,
        object: &ObjectRef,
    ) -> Result<Option<LocatedObject>, String>;
}

/// Rebuildable discovery catalog. Large observation data remains in each collection artifact.
#[derive(Clone, Debug, Default)]
pub struct CollectionCatalog {
    records: Arc<RwLock<HashMap<CollectionId, CollectionRecord>>>,
    /// Locators returned with embedding samples are authoritative for the pinned source revision.
    /// Retaining them makes the common click path O(1); exact lookup still falls back to Parquet.
    locators: Arc<RwLock<HashMap<(CollectionId, ObjectRef), LocatedObject>>>,
    catalog_path: Arc<Option<PathBuf>>,
}

impl CollectionCatalog {
    fn with_records(
        &self,
        records: HashMap<CollectionId, CollectionRecord>,
    ) -> Result<Self, String> {
        self.persist_records(&records)?;
        Ok(Self {
            records: Arc::new(RwLock::new(records)),
            locators: Arc::default(),
            catalog_path: self.catalog_path.clone(),
        })
    }

    /// Build an immutable catalogue generation without mutating the generation currently served
    /// to readers. The caller installs the returned owner together with the matching dataset
    /// catalogue snapshot.
    pub fn generation_from_manifests(&self, manifests: &[PathBuf]) -> Result<Self, String> {
        let mut records = HashMap::new();
        for manifest_path in manifests {
            let record = load_collection_record(manifest_path)?;
            if records.insert(record.manifest.id.clone(), record).is_some() {
                return Err("duplicate collection ID across configured analysis roots".into());
            }
        }
        self.with_records(records)
    }

    /// Produce a successor generation for an incremental publication.
    pub fn generation_with_upserts(&self, manifests: &[PathBuf]) -> Result<Self, String> {
        let additions = manifests
            .iter()
            .map(|path| load_collection_record(path))
            .collect::<Result<Vec<_>, _>>()?;
        let mut records = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .clone();
        for record in additions {
            records.insert(record.manifest.id.clone(), record);
        }
        self.with_records(records)
    }

    pub fn detached_generation(&self) -> Result<Self, String> {
        let records = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .clone();
        self.with_records(records)
    }

    pub fn manifest_paths(&self) -> Result<Vec<PathBuf>, String> {
        let mut paths = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .values()
            .map(|record| record.manifest_path.clone())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        Ok(paths)
    }

    pub fn open(state_root: Option<&Path>) -> Result<Self, String> {
        let catalog_path = if let Some(root) = state_root {
            std::fs::create_dir_all(root)
                .map_err(|error| format!("create state directory {}: {error}", root.display()))?;
            Some(root.join("collections.sqlite3"))
        } else {
            None
        };
        let catalog = Self {
            records: Arc::default(),
            locators: Arc::default(),
            catalog_path: Arc::new(catalog_path),
        };
        catalog.initialize_sqlite()?;
        Ok(catalog)
    }

    fn initialize_sqlite(&self) -> Result<(), String> {
        let Some(path) = self.catalog_path.as_ref() else {
            return Ok(());
        };
        let connection = rusqlite::Connection::open(path).map_err(|error| error.to_string())?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS collections (
                    collection_id TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    manifest_path TEXT NOT NULL,
                    created_at_ms INTEGER NOT NULL,
                    source_dataset_ids_json TEXT NOT NULL,
                    status TEXT NOT NULL,
                    last_observed_revision TEXT NOT NULL
                );",
            )
            .map_err(|error| error.to_string())
    }

    fn persist_records(
        &self,
        records: &HashMap<CollectionId, CollectionRecord>,
    ) -> Result<(), String> {
        let Some(path) = self.catalog_path.as_ref() else {
            return Ok(());
        };
        let mut connection = rusqlite::Connection::open(path).map_err(|error| error.to_string())?;
        let transaction = connection
            .transaction()
            .map_err(|error| error.to_string())?;
        transaction
            .execute("DELETE FROM collections", [])
            .map_err(|error| error.to_string())?;
        for record in records.values() {
            let source_ids = serde_json::to_string(
                &record
                    .manifest
                    .sources
                    .iter()
                    .map(|source| &source.dataset_id.0)
                    .collect::<Vec<_>>(),
            )
            .map_err(|error| error.to_string())?;
            let revision = record
                .manifest
                .sources
                .iter()
                .map(|source| source.revision.as_str())
                .collect::<Vec<_>>()
                .join("|");
            transaction
                .execute(
                    "INSERT INTO collections (
                        collection_id, display_name, manifest_path, created_at_ms,
                        source_dataset_ids_json, status, last_observed_revision
                    ) VALUES (?1, ?2, ?3, ?4, ?5, 'available', ?6)",
                    rusqlite::params![
                        record.manifest.id.0,
                        record.manifest.display_name,
                        record.manifest_path.to_string_lossy(),
                        record.manifest.provenance.created_at_ms,
                        source_ids,
                        revision,
                    ],
                )
                .map_err(|error| error.to_string())?;
        }
        transaction.commit().map_err(|error| error.to_string())
    }

    fn visit_rows<F>(&self, id: &CollectionId, mut visit: F) -> Result<Option<()>, String>
    where
        F: FnMut(&CollectionSource, &parquet::record::Row) -> Result<(), String>,
    {
        let record = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .get(id)
            .cloned();
        let Some(record) = record else {
            return Ok(None);
        };
        let root = record
            .manifest_path
            .parent()
            .ok_or_else(|| "collection manifest has no parent".to_owned())?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        for source in &record.manifest.sources {
            let candidate = root.join(&source.observation_path);
            let path = candidate.canonicalize().map_err(|error| {
                format!("open collection partition {}: {error}", candidate.display())
            })?;
            if !path.starts_with(&root) {
                return Err("collection partition escapes its artifact directory".into());
            }
            let reader =
                SerializedFileReader::new(File::open(path).map_err(|error| error.to_string())?)
                    .map_err(|error| error.to_string())?;
            for row in reader
                .get_row_iter(None)
                .map_err(|error| error.to_string())?
            {
                visit(source, &row.map_err(|error| error.to_string())?)?;
            }
        }
        Ok(Some(()))
    }

    #[cfg(test)]
    pub fn replace_from_roots(&self, roots: &[PathBuf]) -> Result<(), String> {
        let manifests = roots
            .iter()
            .map(|root| discover_manifests(root))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        self.replace_from_manifests(&manifests)
    }

    /// Install manifests found by the server's unified catalog walk. Parsing and validation stay
    /// here so collection semantics retain one owner; only redundant directory traversal moves
    /// out of this module.
    pub fn replace_from_manifests(&self, manifests: &[PathBuf]) -> Result<(), String> {
        let generation = self.generation_from_manifests(manifests)?;
        let records = generation
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .clone();
        *self
            .records
            .write()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())? = records;
        self.locators
            .write()
            .map_err(|_| "collection locator cache lock was poisoned".to_owned())?
            .clear();
        Ok(())
    }

    pub fn summaries(&self) -> Result<Vec<CollectionSummary>, String> {
        let records = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?;
        let mut summaries = records
            .values()
            .map(|record| CollectionSummary {
                id: record.manifest.id.clone(),
                display_name: record.manifest.display_name.clone(),
                observation_count: record.manifest.observation_count,
                source_count: record.manifest.sources.len() as u64,
                embedding_count: record.manifest.embeddings.len() as u64,
                created_at_ms: record.manifest.provenance.created_at_ms,
            })
            .collect::<Vec<_>>();
        summaries.sort_by(|left, right| {
            left.display_name
                .to_lowercase()
                .cmp(&right.display_name.to_lowercase())
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(summaries)
    }

    pub fn manifest(&self, id: &CollectionId) -> Result<Option<CollectionManifest>, String> {
        Ok(self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .get(id)
            .map(|record| record.manifest.clone()))
    }

    pub fn refresh_image_metadata<F>(
        &self,
        id: &CollectionId,
        mut resolve: F,
    ) -> Result<Option<CollectionManifest>, String>
    where
        F: FnMut(
            &str,
        ) -> Result<
            (
                String,
                std::collections::BTreeMap<String, ImageMetadataProperty>,
            ),
            String,
        >,
    {
        let record = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .get(id)
            .cloned();
        let Some(mut record) = record else {
            return Ok(None);
        };
        record
            .manifest
            .columns
            .retain(|column| column.scope != CollectionColumnScope::Dataset);
        for source in &mut record.manifest.sources {
            let (revision, properties) = resolve(&source.dataset_id.0)?;
            source.image_metadata_revision = Some(revision);
            source.image_metadata = properties;
        }
        record.manifest.schema_version = newvolim_protocol::COLLECTION_MANIFEST_VERSION;
        let mut declarations = ImageMetadataSchemaAccumulator::default();
        for source in &record.manifest.sources {
            declarations.observe(&source.image_metadata)?;
        }
        let source_count = declarations.document_count();
        for declaration in declarations.finish() {
            let name = declaration.key;
            if record
                .manifest
                .columns
                .iter()
                .any(|column| column.name == name)
            {
                return Err(format!(
                    "image metadata column {name:?} collides with an observation column"
                ));
            }
            record.manifest.columns.push(CollectionColumn {
                name,
                data_type: declaration.value_kind.into(),
                role: CollectionColumnRole::ImageMetadata,
                scope: CollectionColumnScope::Dataset,
                display_name: declaration.display_name,
                unit: declaration.unit,
                nullable: declaration.present < source_count,
                categories: declaration.categories,
            });
        }
        record.manifest.validate()?;
        let temporary = record.manifest_path.with_extension("json.metadata.tmp");
        std::fs::write(
            &temporary,
            serde_json::to_vec_pretty(&record.manifest).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        std::fs::rename(&temporary, &record.manifest_path).map_err(|error| error.to_string())?;
        let manifest = record.manifest.clone();
        let mut records = self
            .records
            .write()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?;
        records.insert(id.clone(), record);
        self.persist_records(&records)?;
        Ok(Some(manifest))
    }

    pub fn embedding_sample(
        &self,
        id: &CollectionId,
        embedding_id: &EmbeddingId,
        limit: u32,
    ) -> Result<Option<EmbeddingSample>, String> {
        let record = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .get(id)
            .cloned();
        let Some(record) = record else {
            return Ok(None);
        };
        let embedding = record
            .manifest
            .embeddings
            .iter()
            .find(|embedding| &embedding.id == embedding_id)
            .ok_or_else(|| "embedding not found".to_owned())?;
        let limit = limit.clamp(1, 100_000) as u64;
        let stride = record.manifest.observation_count.div_ceil(limit).max(1);
        let collection_root = record
            .manifest_path
            .parent()
            .ok_or_else(|| "collection manifest has no parent".to_owned())?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let mut points = Vec::with_capacity(limit as usize);
        let mut row_index = 0_u64;
        for source in &record.manifest.sources {
            let path = collection_root.join(&source.observation_path);
            let canonical = path.canonicalize().map_err(|error| {
                format!("open collection partition {}: {error}", path.display())
            })?;
            if !canonical.starts_with(&collection_root) {
                return Err("collection partition escapes its artifact directory".into());
            }
            let reader = SerializedFileReader::new(
                File::open(&canonical).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            for row in reader
                .get_row_iter(None)
                .map_err(|error| error.to_string())?
            {
                let row = row.map_err(|error| error.to_string())?;
                let selected = row_index % stride == 0 && points.len() < limit as usize;
                row_index += 1;
                if !selected {
                    continue;
                }
                let fields = RowFields::new(&row);
                let object_id = integer_field(fields, "object_id")?;
                let timepoint = optional_integer_field(fields, "timepoint")?
                    .map(|value| {
                        u32::try_from(value).map_err(|_| "timepoint exceeds u32".to_owned())
                    })
                    .transpose()?;
                let coordinates = embedding
                    .coordinate_columns
                    .iter()
                    .map(|name| numeric_field(fields, name).map(|value| value as f32))
                    .collect::<Result<Vec<_>, _>>()?;
                let locator = locator_fields(fields)?;
                let object = ObjectRef {
                    authority: source.authority.clone(),
                    dataset_id: source.dataset_id.clone(),
                    table_id: source.table_id.clone(),
                    identity_domain: source.identity_domain.clone(),
                    object_id,
                    timepoint,
                };
                let located = LocatedObject {
                    object: object.clone(),
                    source_revision: source.revision.clone(),
                    locator: locator.clone(),
                    stale: false,
                };
                self.locators
                    .write()
                    .map_err(|_| "collection locator cache lock was poisoned".to_owned())?
                    .insert((id.clone(), object.clone()), located);
                points.push(EmbeddingPoint {
                    object,
                    source_revision: source.revision.clone(),
                    locator,
                    coordinates,
                    color_value: None,
                    color_category: None,
                });
            }
        }
        Ok(Some(EmbeddingSample {
            embedding_id: embedding_id.clone(),
            coordinate_columns: embedding.coordinate_columns.clone(),
            total_count: record.manifest.observation_count,
            points,
            color_encoding: None,
        }))
    }

    pub fn locate(
        &self,
        id: &CollectionId,
        object: &ObjectRef,
    ) -> Result<Option<LocatedObject>, String> {
        if let Some(located) = self
            .locators
            .read()
            .map_err(|_| "collection locator cache lock was poisoned".to_owned())?
            .get(&(id.clone(), object.clone()))
            .cloned()
        {
            return Ok(Some(located));
        }
        let record = self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .get(id)
            .cloned();
        let Some(record) = record else {
            return Ok(None);
        };
        let source = record
            .manifest
            .sources
            .iter()
            .find(|source| {
                source.dataset_id == object.dataset_id
                    && source.table_id == object.table_id
                    && source.identity_domain == object.identity_domain
            })
            .ok_or_else(|| "object source is not part of this collection".to_owned())?;
        let collection_root = record
            .manifest_path
            .parent()
            .ok_or_else(|| "collection manifest has no parent".to_owned())?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let path = collection_root.join(&source.observation_path);
        let canonical = path
            .canonicalize()
            .map_err(|error| format!("open collection partition {}: {error}", path.display()))?;
        if !canonical.starts_with(&collection_root) {
            return Err("collection partition escapes its artifact directory".into());
        }
        let reader =
            SerializedFileReader::new(File::open(canonical).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        for row in reader
            .get_row_iter(None)
            .map_err(|error| error.to_string())?
        {
            let row = row.map_err(|error| error.to_string())?;
            let fields = RowFields::new(&row);
            if integer_field(fields, "object_id")? != object.object_id {
                continue;
            }
            let row_timepoint = optional_integer_field(fields, "timepoint")?
                .map(|value| u32::try_from(value).map_err(|_| "timepoint exceeds u32".to_owned()))
                .transpose()?;
            if row_timepoint != object.timepoint {
                continue;
            }
            let located = LocatedObject {
                object: object.clone(),
                source_revision: source.revision.clone(),
                locator: locator_fields(fields)?,
                stale: false,
            };
            self.locators
                .write()
                .map_err(|_| "collection locator cache lock was poisoned".to_owned())?
                .insert((id.clone(), object.clone()), located.clone());
            return Ok(Some(located));
        }
        Err("object is absent from its collection partition".into())
    }
}

fn load_collection_record(manifest_path: &Path) -> Result<CollectionRecord, String> {
    let file = File::open(manifest_path)
        .map_err(|error| format!("open {}: {error}", manifest_path.display()))?;
    let manifest: CollectionManifest = serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("parse {}: {error}", manifest_path.display()))?;
    manifest
        .validate()
        .map_err(|error| format!("validate {}: {error}", manifest_path.display()))?;
    Ok(CollectionRecord {
        manifest_path: manifest_path.to_owned(),
        manifest,
    })
}

impl CollectionQueryEngine for CollectionCatalog {
    fn histogram(
        &self,
        collection: &CollectionId,
        request: &CollectionHistogramRequest,
    ) -> Result<Option<CollectionHistogram>, String> {
        let predicates =
            compile_query_predicates(self, collection, &request.column, &request.predicates)?;
        let manifest = self
            .manifest(collection)?
            .ok_or_else(|| "collection not found".to_owned())?;
        let group_column = request
            .group_by
            .as_ref()
            .map(|name| {
                let column = manifest
                    .columns
                    .iter()
                    .find(|column| column.name == *name)
                    .ok_or_else(|| format!("collection has no column {name}"))?;
                if !matches!(
                    column.data_type,
                    CollectionColumnType::Categorical | CollectionColumnType::Boolean
                ) {
                    return Err(format!("collection column {name} is not categorical"));
                }
                if !(2..=12).contains(&column.categories.len()) {
                    return Err(format!(
                        "collection column {name} has {} categories; grouped histograms require 2 to 12",
                        column.categories.len()
                    ));
                }
                Ok(column)
            })
            .transpose()?;
        let categories = group_column
            .map(|column| column.categories.clone())
            .unwrap_or_default();
        let category_index = categories
            .iter()
            .enumerate()
            .map(|(index, value)| (value.clone(), index))
            .collect::<HashMap<_, _>>();
        let bins = usize::from(request.bins.clamp(2, 512));
        let mut values = Vec::new();
        let mut grouped_values = vec![Vec::new(); categories.len()];
        let mut grouped_missing = vec![0_u64; categories.len()];
        let mut missing_count = 0_u64;
        let mut total_count = 0_u64;
        let visited = self.visit_rows(collection, |source, row| {
            total_count += 1;
            let fields = RowFields::new(row);
            if !matches_collection_predicates(&predicates, source, fields)? {
                return Ok(());
            }
            let group = group_column
                .and_then(|column| categorical_value(source, column.scope, &column.name))
                .and_then(|value| category_index.get(&value).copied());
            match optional_numeric_field(fields, &request.column)? {
                Some(value) => {
                    values.push(value);
                    if let Some(group) = group {
                        grouped_values[group].push(value);
                    }
                }
                None => {
                    missing_count += 1;
                    if let Some(group) = group {
                        grouped_missing[group] += 1;
                    }
                }
            }
            Ok(())
        })?;
        if visited.is_none() {
            return Ok(None);
        }
        let range = values.iter().fold(
            [f64::INFINITY, f64::NEG_INFINITY],
            |[minimum, maximum], value| [minimum.min(*value), maximum.max(*value)],
        );
        let range = if range[0].is_finite() {
            range
        } else {
            [0.0, 1.0]
        };
        let span = (range[1] - range[0]).max(f64::EPSILON);
        let mut counts = vec![0_u64; bins];
        for value in &values {
            let index = (((*value - range[0]) / span) * bins as f64).floor() as usize;
            counts[index.min(bins - 1)] += 1;
        }
        let groups = categories
            .into_iter()
            .enumerate()
            .map(|(group, value)| {
                let mut group_counts = vec![0_u64; bins];
                for item in &grouped_values[group] {
                    let index = (((*item - range[0]) / span) * bins as f64).floor() as usize;
                    group_counts[index.min(bins - 1)] += 1;
                }
                CollectionHistogramGroup {
                    display_name: value.clone(),
                    value,
                    color_srgb: categorical_color(group),
                    counts: group_counts,
                    matching_count: grouped_values[group].len() as u64,
                    missing_count: grouped_missing[group],
                }
            })
            .collect();
        Ok(Some(CollectionHistogram {
            column: request.column.clone(),
            range,
            counts,
            matching_count: values.len() as u64,
            missing_count,
            total_count,
            groups,
        }))
    }

    fn embedding(
        &self,
        collection: &CollectionId,
        request: &CollectionEmbeddingQuery,
    ) -> Result<Option<EmbeddingSample>, String> {
        let manifest = match self.manifest(collection)? {
            Some(manifest) => manifest,
            None => return Ok(None),
        };
        let embedding = manifest
            .embeddings
            .iter()
            .find(|embedding| embedding.id == request.embedding_id)
            .ok_or_else(|| "embedding not found".to_owned())?;
        let axes = if request.axes.is_empty() {
            embedding
                .coordinate_columns
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
        } else {
            request.axes.clone()
        };
        if !(2..=3).contains(&axes.len())
            || axes.iter().collect::<std::collections::HashSet<_>>().len() != axes.len()
            || axes
                .iter()
                .any(|axis| !embedding.coordinate_columns.contains(axis))
        {
            return Err(
                "embedding query axes must be two or three distinct stored coordinates".into(),
            );
        }
        let predicates = compile_query_predicates(
            self,
            collection,
            embedding
                .coordinate_columns
                .first()
                .ok_or_else(|| "embedding has no coordinates".to_owned())?,
            &request.predicates,
        )?;
        if let Some(column) = &request.color_column {
            compile_query_predicates(self, collection, column, &[])?;
        }
        let color_column = request
            .color_column
            .as_ref()
            .and_then(|name| manifest.columns.iter().find(|column| &column.name == name));
        let category_values = color_column
            .filter(|column| {
                matches!(
                    column.data_type,
                    newvolim_protocol::CollectionColumnType::Categorical
                        | newvolim_protocol::CollectionColumnType::Boolean
                )
            })
            .map(|column| column.categories.clone())
            .unwrap_or_default();
        let category_index = category_values
            .iter()
            .enumerate()
            .map(|(index, value)| (value.as_str(), index as u32))
            .collect::<HashMap<_, _>>();
        let mut category_counts = vec![0_u64; category_values.len()];
        let mut matching = 0_u64;
        self.visit_rows(collection, |source, row| {
            if matches_collection_predicates(&predicates, source, RowFields::new(row))? {
                matching += 1;
                if let Some(column) = color_column {
                    if let Some(value) = categorical_value(source, column.scope, &column.name) {
                        if let Some(index) = category_index.get(value.as_str()) {
                            category_counts[*index as usize] += 1;
                        }
                    }
                }
            }
            Ok(())
        })?;
        let limit = u64::from(request.limit.clamp(1, 100_000));
        let stride = matching.div_ceil(limit).max(1);
        let mut match_index = 0_u64;
        let mut points = Vec::with_capacity(matching.min(limit) as usize);
        self.visit_rows(collection, |source, row| {
            let fields = RowFields::new(row);
            if !matches_collection_predicates(&predicates, source, fields)? {
                return Ok(());
            }
            let selected = match_index % stride == 0 && points.len() < limit as usize;
            match_index += 1;
            if !selected {
                return Ok(());
            }
            let object = ObjectRef {
                authority: source.authority.clone(),
                dataset_id: source.dataset_id.clone(),
                table_id: source.table_id.clone(),
                identity_domain: source.identity_domain.clone(),
                object_id: integer_field(fields, "object_id")?,
                timepoint: optional_integer_field(fields, "timepoint")?
                    .map(|value| {
                        u32::try_from(value).map_err(|_| "timepoint exceeds u32".to_owned())
                    })
                    .transpose()?,
            };
            let locator = locator_fields(fields)?;
            let point = EmbeddingPoint {
                object: object.clone(),
                source_revision: source.revision.clone(),
                locator: locator.clone(),
                coordinates: axes
                    .iter()
                    .map(|column| numeric_field(fields, column).map(|value| value as f32))
                    .collect::<Result<Vec<_>, _>>()?,
                color_value: request
                    .color_column
                    .as_ref()
                    .filter(|_| {
                        color_column.is_some_and(|column| {
                            column.scope == CollectionColumnScope::Observation
                        })
                    })
                    .map(|column| optional_numeric_field(fields, column))
                    .transpose()?
                    .flatten(),
                color_category: color_column
                    .and_then(|column| categorical_value(source, column.scope, &column.name))
                    .and_then(|value| category_index.get(value.as_str()).copied()),
            };
            self.locators
                .write()
                .map_err(|_| "collection locator cache lock was poisoned".to_owned())?
                .insert(
                    (collection.clone(), object.clone()),
                    LocatedObject {
                        object,
                        source_revision: source.revision.clone(),
                        locator,
                        stale: false,
                    },
                );
            points.push(point);
            Ok(())
        })?;
        Ok(Some(EmbeddingSample {
            embedding_id: request.embedding_id.clone(),
            coordinate_columns: axes,
            total_count: matching,
            points,
            color_encoding: (!category_values.is_empty()).then(|| {
                CollectionColorEncoding::Categorical {
                    categories: category_values
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| CollectionCategory {
                            display_name: value.clone(),
                            value,
                            color_srgb: categorical_color(index),
                            count: category_counts[index],
                        })
                        .collect(),
                }
            }),
        }))
    }

    fn lookup(
        &self,
        collection: &CollectionId,
        object: &ObjectRef,
    ) -> Result<Option<LocatedObject>, String> {
        self.locate(collection, object)
    }
}

fn categorical_value(
    source: &CollectionSource,
    scope: CollectionColumnScope,
    name: &str,
) -> Option<String> {
    if scope != CollectionColumnScope::Dataset {
        return None;
    }
    source.image_metadata.get(name)?.category_text()
}

fn categorical_color(index: usize) -> [u8; 3] {
    const OKABE_ITO: [[u8; 3]; 8] = [
        [0, 114, 178],
        [230, 159, 0],
        [0, 158, 115],
        [204, 121, 167],
        [86, 180, 233],
        [213, 94, 0],
        [240, 228, 66],
        [0, 0, 0],
    ];
    OKABE_ITO[index % OKABE_ITO.len()]
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum CollectionScalarColumn {
    Observation(String),
    Dataset(String),
}

fn compile_query_predicates(
    catalog: &CollectionCatalog,
    collection: &CollectionId,
    value_column: &str,
    predicates: &[CollectionRangePredicate],
) -> Result<CompiledScalarPredicates<CollectionScalarColumn>, String> {
    let manifest = catalog
        .manifest(collection)?
        .ok_or_else(|| "collection not found".to_owned())?;
    let known = |name: &str| manifest.columns.iter().any(|column| column.name == name);
    if !known(value_column) {
        return Err(format!("collection has no column {value_column}"));
    }
    CompiledScalarPredicates::compile(
        predicates.iter().map(|predicate| ScalarRange {
            column: &predicate.column,
            minimum: predicate.minimum,
            maximum: predicate.maximum,
        }),
        RangeOrder::RejectReversed,
        |name| {
            let column = manifest
                .columns
                .iter()
                .find(|column| column.name == name)
                .ok_or_else(|| format!("collection has no column {name}"))?;
            if !matches!(
                column.data_type,
                CollectionColumnType::UnsignedInteger
                    | CollectionColumnType::SignedInteger
                    | CollectionColumnType::Float
            ) {
                return Err(format!("collection column {name} is not numeric"));
            }
            Ok(match column.scope {
                CollectionColumnScope::Observation => {
                    CollectionScalarColumn::Observation(name.to_owned())
                }
                CollectionColumnScope::Dataset => CollectionScalarColumn::Dataset(name.to_owned()),
            })
        },
    )
}

fn matches_collection_predicates(
    predicates: &CompiledScalarPredicates<CollectionScalarColumn>,
    source: &CollectionSource,
    fields: RowFields<'_>,
) -> Result<bool, String> {
    predicates.matches(|column| match column {
        CollectionScalarColumn::Observation(name) => optional_numeric_field(fields, name),
        CollectionScalarColumn::Dataset(name) => Ok(source
            .image_metadata
            .get(name)
            .and_then(image_metadata_number)),
    })
}

fn image_metadata_number(property: &ImageMetadataProperty) -> Option<f64> {
    match property {
        ImageMetadataProperty::Integer { value, .. } => Some(*value as f64),
        ImageMetadataProperty::Float { value, .. } if value.is_finite() => Some(*value),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct RowFields<'a> {
    row: &'a parquet::record::Row,
}

impl<'a> RowFields<'a> {
    fn new(row: &'a parquet::record::Row) -> Self {
        Self { row }
    }

    fn get(self, name: &str) -> Option<&'a Field> {
        self.row
            .get_column_iter()
            .find_map(|(column, value)| (column == name).then_some(value))
    }
}

fn optional_numeric_field(fields: RowFields<'_>, name: &str) -> Result<Option<f64>, String> {
    match fields.get(name) {
        None | Some(Field::Null) => Ok(None),
        Some(value) => field_number(value)
            .map(Some)
            .ok_or_else(|| format!("collection column {name} is not numeric")),
    }
}

fn locator_fields(fields: RowFields<'_>) -> Result<ObjectLocator, String> {
    let locator = ObjectLocator {
        centroid_xyz: [
            numeric_field(fields, "centroid_x")?,
            numeric_field(fields, "centroid_y")?,
            numeric_field(fields, "centroid_z")?,
        ],
        bounds_min_xyz: [
            numeric_field(fields, "bounds_min_x")?,
            numeric_field(fields, "bounds_min_y")?,
            numeric_field(fields, "bounds_min_z")?,
        ],
        bounds_max_xyz: [
            numeric_field(fields, "bounds_max_x")?,
            numeric_field(fields, "bounds_max_y")?,
            numeric_field(fields, "bounds_max_z")?,
        ],
    };
    locator.validate()?;
    Ok(locator)
}

fn numeric_field(fields: RowFields<'_>, name: &str) -> Result<f64, String> {
    let value = fields
        .get(name)
        .ok_or_else(|| format!("collection partition lacks column {name}"))?;
    let number =
        field_number(value).ok_or_else(|| format!("collection column {name} is not numeric"))?;
    number
        .is_finite()
        .then_some(number)
        .ok_or_else(|| format!("collection column {name} is not finite"))
}

fn integer_field(fields: RowFields<'_>, name: &str) -> Result<u64, String> {
    let value = fields
        .get(name)
        .ok_or_else(|| format!("collection partition lacks column {name}"))?;
    field_unsigned_integer(value)
        .ok_or_else(|| format!("collection column {name} is not an unsigned integer"))
}

fn optional_integer_field(fields: RowFields<'_>, name: &str) -> Result<Option<u64>, String> {
    match fields.get(name) {
        None | Some(Field::Null) => Ok(None),
        Some(value) => field_unsigned_integer(value)
            .map(Some)
            .ok_or_else(|| format!("collection column {name} is not an unsigned integer")),
    }
}

fn field_number(value: &Field) -> Option<f64> {
    Some(match value {
        Field::Byte(value) => f64::from(*value),
        Field::Short(value) => f64::from(*value),
        Field::Int(value) => f64::from(*value),
        Field::Long(value) => *value as f64,
        Field::UByte(value) => f64::from(*value),
        Field::UShort(value) => f64::from(*value),
        Field::UInt(value) => f64::from(*value),
        Field::ULong(value) => *value as f64,
        Field::Float16(value) => f64::from(value.to_f32()),
        Field::Float(value) => f64::from(*value),
        Field::Double(value) => *value,
        // Decimal is not produced by ROZT collection jobs. Preserve imported decimal support
        // without formatting or allocating in the primitive numeric hot path.
        Field::Decimal(value) => decimal_number(value)?,
        _ => return None,
    })
}

fn decimal_number(value: &parquet::data_type::Decimal) -> Option<f64> {
    use parquet::data_type::Decimal;

    let (unscaled, scale) = match value {
        Decimal::Int32 { value, scale, .. } => (f64::from(i32::from_be_bytes(*value)), *scale),
        Decimal::Int64 { value, scale, .. } => (i64::from_be_bytes(*value) as f64, *scale),
        Decimal::Bytes { value, scale, .. } => {
            let bytes = value.data();
            let mut unscaled = if bytes.first().is_some_and(|byte| byte & 0x80 != 0) {
                -1.0
            } else {
                0.0
            };
            for byte in bytes {
                unscaled = unscaled * 256.0 + f64::from(*byte);
            }
            (unscaled, *scale)
        }
    };
    let result = unscaled * 10_f64.powi(scale.saturating_neg());
    result.is_finite().then_some(result)
}

fn field_unsigned_integer(value: &Field) -> Option<u64> {
    match value {
        Field::Byte(value) => u64::try_from(*value).ok(),
        Field::Short(value) => u64::try_from(*value).ok(),
        Field::Int(value) => u64::try_from(*value).ok(),
        Field::Long(value) => u64::try_from(*value).ok(),
        Field::UByte(value) => Some(u64::from(*value)),
        Field::UShort(value) => Some(u64::from(*value)),
        Field::UInt(value) => Some(u64::from(*value)),
        Field::ULong(value) => Some(*value),
        _ => None,
    }
}

#[cfg(test)]
fn discover_manifests(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut pending = vec![root.to_owned()];
    let mut manifests = Vec::new();
    while let Some(directory) = pending.pop() {
        let manifest = directory.join("collection.json");
        if directory
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".rozt-analysis"))
            && manifest.is_file()
        {
            manifests.push(manifest);
            continue;
        }
        let mut children = std::fs::read_dir(&directory)
            .map_err(|error| format!("scan {}: {error}", directory.display()))?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                entry
                    .file_type()
                    .ok()
                    .filter(|kind| kind.is_dir() && !kind.is_symlink())
                    .and_then(|_| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        // Analysis collections are siblings of image datasets. Descending into a
                        // Zarr store would walk millions of chunk directories and cannot discover
                        // a valid collection artifact by design.
                        let skip = name.starts_with('.')
                            || name.ends_with(".zarr")
                            || name.ends_with(".n5")
                            || matches!(name.as_str(), "target" | "node_modules");
                        (!skip).then(|| entry.path())
                    })
            })
            .collect::<Vec<_>>();
        children.sort_unstable();
        pending.extend(children.into_iter().rev());
    }
    manifests.sort_unstable();
    Ok(manifests)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newvolim_protocol::{
        CollectionColumn, CollectionColumnRole, CollectionColumnType, CollectionEmbedding,
        CollectionProvenance, CollectionSource, DatasetId, EmbeddingId, IdentityDomain,
        ObjectTableId, COLLECTION_MANIFEST_VERSION,
    };

    #[test]
    fn discovery_is_recursive_and_collection_directories_are_atomic() {
        let root = tempfile::tempdir().unwrap();
        let collection = root.path().join("nested/cells.rozt-analysis");
        std::fs::create_dir_all(&collection).unwrap();
        let manifest = CollectionManifest {
            schema_version: COLLECTION_MANIFEST_VERSION,
            id: CollectionId::from("cells"),
            display_name: "Cells".into(),
            observation_count: 2,
            sources: vec![CollectionSource {
                authority: None,
                dataset_id: DatasetId::from("image-a"),
                table_id: ObjectTableId::from("cells"),
                identity_domain: IdentityDomain::from("label-cells"),
                revision: "r1".into(),
                locator_space: newvolim_protocol::LocatorCoordinateSpace::Voxel,
                uri: None,
                observation_path: "observations/dataset_id=image-a/part.parquet".into(),
                image_metadata_revision: None,
                image_metadata: Default::default(),
            }],
            columns: ["umap_x", "umap_y", "umap_z"]
                .into_iter()
                .map(|name| CollectionColumn {
                    name: name.into(),
                    data_type: CollectionColumnType::Float,
                    role: CollectionColumnRole::EmbeddingCoordinate,
                    scope: CollectionColumnScope::Observation,
                    display_name: None,
                    unit: None,
                    nullable: false,
                    categories: Vec::new(),
                })
                .collect(),
            embeddings: vec![CollectionEmbedding {
                id: EmbeddingId::from("umap"),
                display_name: "UMAP".into(),
                coordinate_columns: vec!["umap_x".into(), "umap_y".into(), "umap_z".into()],
                algorithm: None,
                parameters: None,
                random_seed: None,
                diagnostics: None,
            }],
            display_recipes: Vec::new(),
            dataset_display_recipes: Vec::new(),
            vector_store: None,
            provenance: CollectionProvenance {
                producing_job_id: None,
                feature_model_id: None,
                feature_model_revision: None,
                normalization: None,
                created_at_ms: 1,
            },
        };
        let partition = collection.join("observations/dataset_id=image-a");
        std::fs::create_dir_all(&partition).unwrap();
        write_fixture_partition(&partition.join("part.parquet"));
        std::fs::write(
            collection.join("collection.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let catalog = CollectionCatalog::open(Some(&root.path().join("state"))).unwrap();
        catalog
            .replace_from_roots(&[root.path().to_owned()])
            .unwrap();
        assert_eq!(catalog.summaries().unwrap().len(), 1);
        assert_eq!(
            catalog
                .manifest(&CollectionId::from("cells"))
                .unwrap()
                .unwrap(),
            manifest
        );
        let sample = catalog
            .embedding_sample(&CollectionId::from("cells"), &EmbeddingId::from("umap"), 10)
            .unwrap()
            .unwrap();
        assert_eq!(sample.points.len(), 2);
        assert_eq!(sample.points[1].object.object_id, 22);
        assert_eq!(sample.points[1].coordinates, [3.0, 4.0, 6.0]);
        let located = catalog
            .locate(&CollectionId::from("cells"), &sample.points[1].object)
            .unwrap()
            .unwrap();
        assert_eq!(located.locator.centroid_xyz, [20.0, 21.0, 2.0]);
        let histogram = catalog
            .histogram(
                &CollectionId::from("cells"),
                &CollectionHistogramRequest {
                    column: "umap_x".into(),
                    bins: 4,
                    predicates: Vec::new(),
                    group_by: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(histogram.counts.iter().sum::<u64>(), 2);
        let gated = catalog
            .embedding(
                &CollectionId::from("cells"),
                &CollectionEmbeddingQuery {
                    embedding_id: EmbeddingId::from("umap"),
                    limit: 10,
                    predicates: vec![CollectionRangePredicate {
                        column: "umap_x".into(),
                        minimum: 2.0,
                        maximum: 4.0,
                    }],
                    color_column: Some("umap_y".into()),
                    axes: vec!["umap_y".into(), "umap_z".into(), "umap_x".into()],
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(gated.total_count, 1);
        assert_eq!(gated.points[0].object.object_id, 22);
        assert_eq!(gated.coordinate_columns, ["umap_y", "umap_z", "umap_x"]);
        assert_eq!(gated.points[0].coordinates, [4.0, 6.0, 3.0]);
        assert_eq!(gated.points[0].color_value, Some(4.0));
        let indexed: i64 =
            rusqlite::Connection::open(root.path().join("state/collections.sqlite3"))
                .unwrap()
                .query_row("SELECT COUNT(*) FROM collections", [], |row| row.get(0))
                .unwrap();
        assert_eq!(indexed, 1);
    }

    fn write_fixture_partition(path: &Path) {
        use arrow_array::{ArrayRef, Float64Array, RecordBatch, UInt32Array, UInt64Array};
        use arrow_schema::{DataType, Field, Schema};
        use parquet::arrow::ArrowWriter;
        use std::sync::Arc;
        let names = [
            ("object_id", DataType::UInt64, false),
            ("timepoint", DataType::UInt32, true),
            ("centroid_x", DataType::Float64, false),
            ("centroid_y", DataType::Float64, false),
            ("centroid_z", DataType::Float64, false),
            ("bounds_min_x", DataType::Float64, false),
            ("bounds_min_y", DataType::Float64, false),
            ("bounds_min_z", DataType::Float64, false),
            ("bounds_max_x", DataType::Float64, false),
            ("bounds_max_y", DataType::Float64, false),
            ("bounds_max_z", DataType::Float64, false),
            ("umap_x", DataType::Float64, false),
            ("umap_y", DataType::Float64, false),
            ("umap_z", DataType::Float64, false),
        ];
        let schema = Arc::new(Schema::new(
            names
                .into_iter()
                .map(|(name, ty, nullable)| Field::new(name, ty, nullable))
                .collect::<Vec<_>>(),
        ));
        let float = |values: [f64; 2]| Arc::new(Float64Array::from(values.to_vec())) as ArrayRef;
        let arrays: Vec<ArrayRef> = vec![
            Arc::new(UInt64Array::from(vec![11, 22])),
            Arc::new(UInt32Array::from(vec![None, Some(3)])),
            float([10.0, 20.0]),
            float([11.0, 21.0]),
            float([1.0, 2.0]),
            float([8.0, 18.0]),
            float([9.0, 19.0]),
            float([0.0, 1.0]),
            float([12.0, 22.0]),
            float([13.0, 23.0]),
            float([2.0, 3.0]),
            float([1.0, 3.0]),
            float([2.0, 4.0]),
            float([5.0, 6.0]),
        ];
        let batch = RecordBatch::try_new(schema.clone(), arrays).unwrap();
        let mut writer =
            ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
    }
}
