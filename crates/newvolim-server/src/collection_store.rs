use std::{
    collections::HashMap,
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use newvolim_protocol::{
    CollectionEmbeddingQuery, CollectionHistogram, CollectionHistogramRequest, CollectionId,
    CollectionManifest, CollectionRangePredicate, CollectionSource, CollectionSummary, EmbeddingId,
    EmbeddingPoint, EmbeddingSample, LocatedObject, ObjectLocator, ObjectRef,
};
use parquet::{
    file::reader::{FileReader, SerializedFileReader},
    record::Field,
};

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
#[derive(Clone, Default)]
pub struct CollectionCatalog {
    records: Arc<RwLock<HashMap<CollectionId, CollectionRecord>>>,
    /// Locators returned with embedding samples are authoritative for the pinned source revision.
    /// Retaining them makes the common click path O(1); exact lookup still falls back to Parquet.
    locators: Arc<RwLock<HashMap<(CollectionId, ObjectRef), LocatedObject>>>,
    catalog_path: Arc<Option<PathBuf>>,
}

impl CollectionCatalog {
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

    pub fn replace_from_roots(&self, roots: &[PathBuf]) -> Result<(), String> {
        let mut records = HashMap::new();
        for root in roots {
            for manifest_path in discover_manifests(root)? {
                let file = File::open(&manifest_path)
                    .map_err(|error| format!("open {}: {error}", manifest_path.display()))?;
                let manifest: CollectionManifest = serde_json::from_reader(BufReader::new(file))
                    .map_err(|error| format!("parse {}: {error}", manifest_path.display()))?;
                manifest
                    .validate()
                    .map_err(|error| format!("validate {}: {error}", manifest_path.display()))?;
                if records
                    .insert(
                        manifest.id.clone(),
                        CollectionRecord {
                            manifest_path,
                            manifest,
                        },
                    )
                    .is_some()
                {
                    return Err("duplicate collection ID across configured analysis roots".into());
                }
            }
        }
        self.persist_records(&records)?;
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
                source_count: record.manifest.sources.len(),
                embedding_count: record.manifest.embeddings.len(),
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

    #[allow(dead_code)]
    pub fn manifest_path(&self, id: &CollectionId) -> Result<Option<PathBuf>, String> {
        Ok(self
            .records
            .read()
            .map_err(|_| "collection catalog lock was poisoned".to_owned())?
            .get(id)
            .map(|record| record.manifest_path.clone()))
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
                let fields = row
                    .get_column_iter()
                    .map(|(name, value)| (name.as_str(), value))
                    .collect::<HashMap<_, _>>();
                let object_id = integer_field(&fields, "object_id")?;
                let timepoint = optional_integer_field(&fields, "timepoint")?
                    .map(|value| {
                        u32::try_from(value).map_err(|_| "timepoint exceeds u32".to_owned())
                    })
                    .transpose()?;
                let coordinates = embedding
                    .coordinate_columns
                    .iter()
                    .map(|name| numeric_field(&fields, name).map(|value| value as f32))
                    .collect::<Result<Vec<_>, _>>()?;
                let locator = locator_fields(&fields)?;
                let object = ObjectRef {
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
                });
            }
        }
        Ok(Some(EmbeddingSample {
            embedding_id: embedding_id.clone(),
            total_count: record.manifest.observation_count,
            points,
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
            let fields = row
                .get_column_iter()
                .map(|(name, value)| (name.as_str(), value))
                .collect::<HashMap<_, _>>();
            if integer_field(&fields, "object_id")? != object.object_id {
                continue;
            }
            let row_timepoint = optional_integer_field(&fields, "timepoint")?
                .map(|value| u32::try_from(value).map_err(|_| "timepoint exceeds u32".to_owned()))
                .transpose()?;
            if row_timepoint != object.timepoint {
                continue;
            }
            let located = LocatedObject {
                object: object.clone(),
                source_revision: source.revision.clone(),
                locator: locator_fields(&fields)?,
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

impl CollectionQueryEngine for CollectionCatalog {
    fn histogram(
        &self,
        collection: &CollectionId,
        request: &CollectionHistogramRequest,
    ) -> Result<Option<CollectionHistogram>, String> {
        validate_query_request(self, collection, &request.column, &request.predicates)?;
        let bins = usize::from(request.bins.clamp(2, 512));
        let mut values = Vec::new();
        let mut missing_count = 0_u64;
        let mut total_count = 0_u64;
        let visited = self.visit_rows(collection, |_, row| {
            total_count += 1;
            let fields = row_fields(row);
            if !matches_predicates(&fields, &request.predicates)? {
                return Ok(());
            }
            match optional_numeric_field(&fields, &request.column)? {
                Some(value) => values.push(value),
                None => missing_count += 1,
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
        Ok(Some(CollectionHistogram {
            column: request.column.clone(),
            range,
            counts,
            matching_count: values.len() as u64,
            missing_count,
            total_count,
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
        validate_query_request(
            self,
            collection,
            embedding
                .coordinate_columns
                .first()
                .ok_or_else(|| "embedding has no coordinates".to_owned())?,
            &request.predicates,
        )?;
        if let Some(column) = &request.color_column {
            validate_query_request(self, collection, column, &[])?;
        }
        let mut matching = 0_u64;
        self.visit_rows(collection, |_, row| {
            if matches_predicates(&row_fields(row), &request.predicates)? {
                matching += 1;
            }
            Ok(())
        })?;
        let limit = u64::from(request.limit.clamp(1, 100_000));
        let stride = matching.div_ceil(limit).max(1);
        let mut match_index = 0_u64;
        let mut points = Vec::with_capacity(matching.min(limit) as usize);
        self.visit_rows(collection, |source, row| {
            let fields = row_fields(row);
            if !matches_predicates(&fields, &request.predicates)? {
                return Ok(());
            }
            let selected = match_index % stride == 0 && points.len() < limit as usize;
            match_index += 1;
            if !selected {
                return Ok(());
            }
            let object = ObjectRef {
                dataset_id: source.dataset_id.clone(),
                table_id: source.table_id.clone(),
                identity_domain: source.identity_domain.clone(),
                object_id: integer_field(&fields, "object_id")?,
                timepoint: optional_integer_field(&fields, "timepoint")?
                    .map(|value| {
                        u32::try_from(value).map_err(|_| "timepoint exceeds u32".to_owned())
                    })
                    .transpose()?,
            };
            let locator = locator_fields(&fields)?;
            let point = EmbeddingPoint {
                object: object.clone(),
                source_revision: source.revision.clone(),
                locator: locator.clone(),
                coordinates: embedding
                    .coordinate_columns
                    .iter()
                    .map(|column| numeric_field(&fields, column).map(|value| value as f32))
                    .collect::<Result<Vec<_>, _>>()?,
                color_value: request
                    .color_column
                    .as_ref()
                    .map(|column| optional_numeric_field(&fields, column))
                    .transpose()?
                    .flatten(),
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
            total_count: matching,
            points,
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

fn validate_query_request(
    catalog: &CollectionCatalog,
    collection: &CollectionId,
    value_column: &str,
    predicates: &[CollectionRangePredicate],
) -> Result<(), String> {
    let manifest = catalog
        .manifest(collection)?
        .ok_or_else(|| "collection not found".to_owned())?;
    let known = |name: &str| manifest.columns.iter().any(|column| column.name == name);
    if !known(value_column) {
        return Err(format!("collection has no column {value_column}"));
    }
    for predicate in predicates {
        if !known(&predicate.column)
            || !predicate.minimum.is_finite()
            || !predicate.maximum.is_finite()
            || predicate.minimum > predicate.maximum
        {
            return Err(format!("invalid range predicate for {}", predicate.column));
        }
    }
    Ok(())
}

fn row_fields(row: &parquet::record::Row) -> HashMap<&str, &Field> {
    row.get_column_iter()
        .map(|(name, value)| (name.as_str(), value))
        .collect()
}

fn matches_predicates(
    fields: &HashMap<&str, &Field>,
    predicates: &[CollectionRangePredicate],
) -> Result<bool, String> {
    for predicate in predicates {
        let Some(value) = optional_numeric_field(fields, &predicate.column)? else {
            return Ok(false);
        };
        if value < predicate.minimum || value > predicate.maximum {
            return Ok(false);
        }
    }
    Ok(true)
}

fn optional_numeric_field(
    fields: &HashMap<&str, &Field>,
    name: &str,
) -> Result<Option<f64>, String> {
    match fields.get(name) {
        None | Some(Field::Null) => Ok(None),
        Some(value) => value
            .to_string()
            .parse::<f64>()
            .map(Some)
            .map_err(|_| format!("collection column {name} is not numeric")),
    }
}

fn locator_fields(fields: &HashMap<&str, &Field>) -> Result<ObjectLocator, String> {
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

fn numeric_field(fields: &HashMap<&str, &Field>, name: &str) -> Result<f64, String> {
    let value = fields
        .get(name)
        .ok_or_else(|| format!("collection partition lacks column {name}"))?;
    let number = value
        .to_string()
        .parse::<f64>()
        .map_err(|_| format!("collection column {name} is not numeric"))?;
    number
        .is_finite()
        .then_some(number)
        .ok_or_else(|| format!("collection column {name} is not finite"))
}

fn integer_field(fields: &HashMap<&str, &Field>, name: &str) -> Result<u64, String> {
    fields
        .get(name)
        .ok_or_else(|| format!("collection partition lacks column {name}"))?
        .to_string()
        .parse::<u64>()
        .map_err(|_| format!("collection column {name} is not an unsigned integer"))
}

fn optional_integer_field(
    fields: &HashMap<&str, &Field>,
    name: &str,
) -> Result<Option<u64>, String> {
    match fields.get(name) {
        None | Some(Field::Null) => Ok(None),
        Some(value) => value
            .to_string()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| format!("collection column {name} is not an unsigned integer")),
    }
}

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
        COLLECTION_MANIFEST_VERSION, CollectionColumn, CollectionColumnRole, CollectionColumnType,
        CollectionEmbedding, CollectionProvenance, CollectionSource, DatasetId, EmbeddingId,
        IdentityDomain, ObjectTableId,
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
                dataset_id: DatasetId::from("image-a"),
                table_id: ObjectTableId::from("cells"),
                identity_domain: IdentityDomain::from("label-cells"),
                revision: "r1".into(),
                locator_space: newvolim_protocol::LocatorCoordinateSpace::Voxel,
                uri: None,
                observation_path: "observations/dataset_id=image-a/part.parquet".into(),
            }],
            columns: ["umap_x", "umap_y"]
                .into_iter()
                .map(|name| CollectionColumn {
                    name: name.into(),
                    data_type: CollectionColumnType::Float,
                    role: CollectionColumnRole::EmbeddingCoordinate,
                    unit: None,
                    nullable: false,
                    categories: Vec::new(),
                })
                .collect(),
            embeddings: vec![CollectionEmbedding {
                id: EmbeddingId::from("umap"),
                display_name: "UMAP".into(),
                coordinate_columns: vec!["umap_x".into(), "umap_y".into()],
                algorithm: None,
                parameters: None,
                random_seed: None,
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
        assert_eq!(sample.points[1].coordinates, [3.0, 4.0]);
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
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(gated.total_count, 1);
        assert_eq!(gated.points[0].object.object_id, 22);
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
        ];
        let batch = RecordBatch::try_new(schema.clone(), arrays).unwrap();
        let mut writer =
            ArrowWriter::try_new(std::fs::File::create(path).unwrap(), schema, None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
    }
}
