use super::{
    env, fs, json, now_ms, write_json_atomic, ArrayRef, ArrowDataType, ArrowField, ArrowSchema,
    BuildCollectionJobPayload, CollectionColumn, CollectionColumnRole, CollectionColumnType,
    CollectionEmbedding, CollectionEmbeddingComputation, CollectionEmbeddingDiagnostics,
    CollectionManifest, CollectionProvenance, CollectionSource, DenseFeatures, EmbeddingResult,
    Float64Array, HashMap, JobManifest, Path, PathBuf, RecordBatch, UInt32Array, UInt64Array,
    UmapOptions,
};

struct ComputedCollectionEmbedding {
    result: EmbeddingResult,
    algorithm: String,
    parameters: serde_json::Value,
    random_seed: Option<u64>,
}

fn compute_collection_embedding(
    payload: &BuildCollectionJobPayload,
    source_roots: &[PathBuf],
) -> Result<Option<ComputedCollectionEmbedding>, String> {
    let feature_columns = payload.embedding.computation.feature_columns();
    if feature_columns.is_empty() {
        return Ok(None);
    }
    let dimensions = 2
        + usize::from(payload.embedding.z_column.is_some())
        + payload.embedding.additional_columns.len();
    let mut row_count = 0_usize;
    for (source, root) in payload.sources.iter().zip(source_roots) {
        let reader =
            ngff_object_table::TableReader::open(&root.join("tables").join(&source.table_id.0))
                .map_err(|error| error.to_string())?;
        row_count = row_count
            .checked_add(
                usize::try_from(reader.spec().row_count)
                    .map_err(|_| "object table is too large for this worker")?,
            )
            .ok_or("collection row count overflow")?;
    }
    let capacity = row_count
        .checked_mul(feature_columns.len())
        .ok_or("feature matrix size overflow")?;
    let mut values = Vec::with_capacity(capacity);
    for (source, root) in payload.sources.iter().zip(source_roots) {
        let reader =
            ngff_object_table::TableReader::open(&root.join("tables").join(&source.table_id.0))
                .map_err(|error| error.to_string())?;
        for start in (0..reader.spec().row_count).step_by(65_536) {
            let end = (start + 65_536).min(reader.spec().row_count);
            let columns = feature_columns
                .iter()
                .map(|column| read_table_f64(&reader, column, start..end))
                .collect::<Result<Vec<_>, _>>()?;
            let batch_rows = usize::try_from(end - start)
                .map_err(|_| "feature batch is too large for this worker")?;
            for row in 0..batch_rows {
                for (column_index, column) in columns.iter().enumerate() {
                    let value = column[row];
                    if !value.is_finite() || value < -(f32::MAX as f64) || value > f32::MAX as f64 {
                        return Err(format!(
                            "non-finite or out-of-range feature in {}/{} row {} column {:?}",
                            source.dataset_id.0,
                            source.table_id.0,
                            start + row as u64,
                            feature_columns[column_index]
                        ));
                    }
                    values.push(value as f32);
                }
            }
        }
    }
    let features = DenseFeatures::new(row_count, feature_columns.len(), values)?;
    let computed = match &payload.embedding.computation {
        CollectionEmbeddingComputation::ExistingColumns => return Ok(None),
        CollectionEmbeddingComputation::Pca { .. } => {
            let result = blockflow_embedding::pca(&features, dimensions)?;
            let parameters = json!({
                "featureColumns": feature_columns,
                "standardization": "zScoreSampleVariance",
                "means": &result.preprocessing.means,
                "scales": &result.preprocessing.scales,
                "constantColumns": &result.preprocessing.constant_columns,
                "explainedVarianceRatio": &result.explained_variance_ratio,
                "implementation": "blockflow-embedding"
            });
            ComputedCollectionEmbedding {
                result,
                algorithm: "pca".into(),
                parameters,
                random_seed: None,
            }
        }
        CollectionEmbeddingComputation::Umap {
            n_neighbors,
            min_dist,
            spread,
            epochs,
            pca_dimensions,
            initialization_seed,
            ..
        } => {
            let options = UmapOptions {
                dimensions,
                n_neighbors: *n_neighbors,
                min_dist: *min_dist,
                spread: *spread,
                epochs: *epochs,
                pca_dimensions: *pca_dimensions,
                initialization_seed: *initialization_seed,
            };
            let result = blockflow_embedding::umap(&features, &options)?;
            let parameters = json!({
                "featureColumns": feature_columns,
                "standardization": "zScoreSampleVariance",
                "means": &result.preprocessing.means,
                "scales": &result.preprocessing.scales,
                "constantColumns": &result.preprocessing.constant_columns,
                "pcaExplainedVarianceRatio": &result.explained_variance_ratio,
                "nNeighbors": n_neighbors,
                "minDist": min_dist,
                "spread": spread,
                "epochs": epochs,
                "pcaDimensions": pca_dimensions,
                "initializationSeed": initialization_seed,
                "neighborSearch": "hnsw-rs",
                "implementation": "umap-rs"
            });
            ComputedCollectionEmbedding {
                result,
                algorithm: "umap".into(),
                parameters,
                // umap-rs uses internal thread-local randomness for negative
                // sampling, so this seed describes PCA initialization only.
                random_seed: None,
            }
        }
    };
    Ok(Some(computed))
}

pub(super) fn run_build_collection(
    job_dir: &Path,
    progress_path: &Path,
    manifest: &JobManifest,
    output_root: &Path,
    payload: BuildCollectionJobPayload,
) -> Result<(), String> {
    use parquet::{
        arrow::ArrowWriter,
        basic::{Compression, ZstdLevel},
        file::properties::WriterProperties,
    };
    use std::sync::Arc;

    let source_roots: Vec<PathBuf> = serde_json::from_str(
        &env::var("ROZT_ADDITIONAL_INPUT_ROOTS")
            .map_err(|_| "ROZT_ADDITIONAL_INPUT_ROOTS is not set")?,
    )
    .map_err(|error| format!("parse resolved collection inputs: {error}"))?;
    if source_roots.len() != payload.sources.len() {
        return Err("resolved collection roots do not match its source list".into());
    }
    let artifact_plan = blockflow::analysis_artifact::AnalysisArtifactPlan::new(
        output_root,
        payload
            .sources
            .iter()
            .map(|source| source.dataset_id.0.clone()),
    )
    .map_err(|error| error.to_string())?;
    artifact_plan.prepare().map_err(|error| error.to_string())?;
    let mut value_columns = payload.measurement_columns.clone();
    for column in [
        Some(payload.embedding.x_column.clone()),
        Some(payload.embedding.y_column.clone()),
        payload.embedding.z_column.clone(),
    ]
    .into_iter()
    .flatten()
    .chain(payload.embedding.additional_columns.iter().cloned())
    {
        if !value_columns.contains(&column) {
            value_columns.push(column);
        }
    }
    let mut arrow_fields = vec![
        ArrowField::new("object_id", ArrowDataType::UInt64, false),
        ArrowField::new("timepoint", ArrowDataType::UInt32, true),
    ];
    for name in [
        "centroid_x",
        "centroid_y",
        "centroid_z",
        "bounds_min_x",
        "bounds_min_y",
        "bounds_min_z",
        "bounds_max_x",
        "bounds_max_y",
        "bounds_max_z",
    ] {
        arrow_fields.push(ArrowField::new(name, ArrowDataType::Float64, false));
    }
    arrow_fields.extend(
        value_columns
            .iter()
            .map(|name| ArrowField::new(name, ArrowDataType::Float64, false)),
    );
    let arrow_schema = Arc::new(ArrowSchema::new(arrow_fields));
    let computes_embedding = !matches!(
        &payload.embedding.computation,
        CollectionEmbeddingComputation::ExistingColumns
    );
    let task_offset = usize::from(computes_embedding);
    let task_count = payload.sources.len() + task_offset;
    let mut progress = blockflow_progress::StreamWriter::create(
        progress_path,
        json!({
            "type":"run_started","schema":blockflow_progress::SCHEMA,
            "version":blockflow_progress::VERSION,"level":"blocks","run":manifest.id,
            "t_unix_ms":now_ms(),"strategy":"collection-embedding-and-partitions",
            "volume":[task_count,1,1],"tasks":task_count,
            "phases":[{"phase":0,"grid":[task_count,1,1],
                "blocks":task_count,"ops":[{"slot":0,"name":"Compute embedding or materialize observation partition"}]}]
        }),
    )
    .map_err(|error| error.to_string())?;
    let mut sequence = 0_u64;
    let computed_embedding = if computes_embedding {
        sequence += 1;
        progress
            .event(
                json!({"type":"task_admitted","phase":0,"index":[0,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        let computed = compute_collection_embedding(&payload, &source_roots)?;
        sequence += 1;
        progress
            .event(
                json!({"type":"task_completed","phase":0,"index":[0,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        computed
    } else {
        None
    };
    let mut source_manifests = Vec::with_capacity(payload.sources.len());
    let mut total_rows = 0_u64;
    let mut global_row_offset = 0_usize;
    let coordinate_columns = [
        Some(payload.embedding.x_column.as_str()),
        Some(payload.embedding.y_column.as_str()),
        payload.embedding.z_column.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(
        payload
            .embedding
            .additional_columns
            .iter()
            .map(String::as_str),
    )
    .collect::<Vec<_>>();
    for (source_index, (source, source_root)) in
        payload.sources.iter().zip(&source_roots).enumerate()
    {
        sequence += 1;
        progress
            .event(
                json!({"type":"task_admitted","phase":0,"index":[source_index + task_offset,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
        let table_root = source_root.join("tables").join(&source.table_id.0);
        let reader =
            ngff_object_table::TableReader::open(&table_root).map_err(|error| error.to_string())?;
        let relative = artifact_plan.partitions[source_index]
            .relative_path
            .to_string_lossy()
            .into_owned();
        let output = fs::File::create(
            artifact_plan
                .partition_path(source_index)
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| format!("create collection partition: {error}"))?;
        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(
                ZstdLevel::try_new(3).map_err(|error| error.to_string())?,
            ))
            .build();
        let mut writer = ArrowWriter::try_new(output, arrow_schema.clone(), Some(properties))
            .map_err(|error| error.to_string())?;
        let rows = reader.spec().row_count;
        total_rows = total_rows.saturating_add(rows);
        for start in (0..rows).step_by(65_536) {
            let end = (start + 65_536).min(rows);
            let ids = read_table_u64(&reader, &source.identity_column, start..end)?;
            let timepoints = match source.timepoint_column.as_deref() {
                Some(column) => read_table_u64(&reader, column, start..end)?
                    .into_iter()
                    .map(|value| {
                        u32::try_from(value)
                            .map(Some)
                            .map_err(|_| "timepoint exceeds u32".to_owned())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                None => vec![None; ids.len()],
            };
            let x = read_table_f64(&reader, &source.x_column, start..end)?;
            let y = read_table_f64(&reader, &source.y_column, start..end)?;
            let z = read_table_f64(&reader, &source.z_column, start..end)?;
            let bounds = if let Some(names) = &source.bounds_columns {
                [
                    read_table_f64(&reader, &names.min_x, start..end)?,
                    read_table_f64(&reader, &names.min_y, start..end)?,
                    read_table_f64(&reader, &names.min_z, start..end)?,
                    read_table_f64(&reader, &names.max_x, start..end)?,
                    read_table_f64(&reader, &names.max_y, start..end)?,
                    read_table_f64(&reader, &names.max_z, start..end)?,
                ]
            } else if let Some(radius_column) = &source.radius_column {
                let radii = read_table_f64(&reader, radius_column, start..end)?;
                for (offset, radius) in radii.iter().copied().enumerate() {
                    if !radius.is_finite() || radius <= 0.0 {
                        return Err(format!(
                            "source {} row {} has invalid radius {radius} in column {radius_column:?}",
                            source_index,
                            start + u64::try_from(offset).map_err(|_| "row offset overflow")?
                        ));
                    }
                }
                [
                    x.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value - radius)
                        .collect(),
                    y.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value - radius)
                        .collect(),
                    z.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value - radius)
                        .collect(),
                    x.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value + radius)
                        .collect(),
                    y.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value + radius)
                        .collect(),
                    z.iter()
                        .zip(&radii)
                        .map(|(value, radius)| value + radius)
                        .collect(),
                ]
            } else {
                let radius = source.fallback_radius;
                [
                    x.iter().map(|value| value - radius).collect(),
                    y.iter().map(|value| value - radius).collect(),
                    z.iter().map(|value| value - radius).collect(),
                    x.iter().map(|value| value + radius).collect(),
                    y.iter().map(|value| value + radius).collect(),
                    z.iter().map(|value| value + radius).collect(),
                ]
            };
            let mut values = HashMap::new();
            for column in &value_columns {
                let coordinate = coordinate_columns.iter().position(|name| *name == column);
                let column_values = match (&computed_embedding, coordinate) {
                    (Some(computed), Some(dimension)) => {
                        let first = global_row_offset
                            + usize::try_from(start).map_err(|_| "row offset overflow")?;
                        let count =
                            usize::try_from(end - start).map_err(|_| "row batch size overflow")?;
                        (first..first + count)
                            .map(|row| {
                                f64::from(
                                    computed.result.coordinates
                                        [row * computed.result.dimensions + dimension],
                                )
                            })
                            .collect()
                    }
                    _ => read_table_f64(&reader, column, start..end)?,
                };
                values.insert(column.clone(), column_values);
            }
            let mut arrays: Vec<ArrayRef> = vec![
                Arc::new(UInt64Array::from(ids)),
                Arc::new(UInt32Array::from(timepoints)),
                Arc::new(Float64Array::from(x)),
                Arc::new(Float64Array::from(y)),
                Arc::new(Float64Array::from(z)),
            ];
            arrays.extend(
                bounds
                    .into_iter()
                    .map(|column| Arc::new(Float64Array::from(column)) as ArrayRef),
            );
            arrays.extend(value_columns.iter().map(|name| {
                Arc::new(Float64Array::from(values.remove(name).unwrap_or_default())) as ArrayRef
            }));
            let batch = RecordBatch::try_new(arrow_schema.clone(), arrays)
                .map_err(|error| error.to_string())?;
            writer.write(&batch).map_err(|error| error.to_string())?;
        }
        writer.close().map_err(|error| error.to_string())?;
        global_row_offset = global_row_offset
            .checked_add(usize::try_from(rows).map_err(|_| "row offset overflow")?)
            .ok_or("row offset overflow")?;
        source_manifests.push(CollectionSource {
            authority: Some(
                source
                    .resolved_authority
                    .clone()
                    .ok_or("collection source authority was not resolved")?,
            ),
            dataset_id: source.dataset_id.clone(),
            table_id: source.table_id.clone(),
            identity_domain: source.identity_domain.clone(),
            revision: source
                .resolved_revision
                .clone()
                .ok_or("collection source revision was not resolved")?,
            locator_space: source.locator_space,
            uri: None,
            observation_path: relative,
            image_metadata_revision: source.resolved_image_metadata_revision.clone(),
            image_metadata: source.resolved_image_metadata.clone(),
        });
        sequence += 1;
        progress
            .event(
                json!({"type":"task_completed","phase":0,"index":[source_index + task_offset,0,0]}),
                sequence,
            )
            .map_err(|error| error.to_string())?;
    }
    let mut columns = value_columns
        .iter()
        .map(|name| CollectionColumn {
            name: name.clone(),
            data_type: CollectionColumnType::Float,
            role: if coordinate_columns.contains(&name.as_str()) {
                CollectionColumnRole::EmbeddingCoordinate
            } else {
                CollectionColumnRole::Measurement
            },
            scope: newvolim_protocol::CollectionColumnScope::Observation,
            display_name: None,
            unit: None,
            nullable: false,
            categories: Vec::new(),
        })
        .collect::<Vec<_>>();
    let mut metadata_columns = std::collections::BTreeMap::<
        String,
        (
            CollectionColumnType,
            Option<String>,
            Option<String>,
            std::collections::BTreeSet<String>,
            bool,
        ),
    >::new();
    for source in &source_manifests {
        for (name, property) in &source.image_metadata {
            let (data_type, display_name, unit, category) = match property {
                newvolim_protocol::ImageMetadataProperty::Categorical {
                    value,
                    display_name,
                    unit,
                    ..
                } => (
                    CollectionColumnType::Categorical,
                    display_name.clone(),
                    unit.clone(),
                    Some(value.clone()),
                ),
                newvolim_protocol::ImageMetadataProperty::String {
                    display_name, unit, ..
                } => (
                    CollectionColumnType::String,
                    display_name.clone(),
                    unit.clone(),
                    None,
                ),
                newvolim_protocol::ImageMetadataProperty::Boolean {
                    value,
                    display_name,
                    unit,
                    ..
                } => (
                    CollectionColumnType::Boolean,
                    display_name.clone(),
                    unit.clone(),
                    Some(value.to_string()),
                ),
                newvolim_protocol::ImageMetadataProperty::Integer {
                    display_name, unit, ..
                } => (
                    CollectionColumnType::SignedInteger,
                    display_name.clone(),
                    unit.clone(),
                    None,
                ),
                newvolim_protocol::ImageMetadataProperty::Float {
                    display_name, unit, ..
                } => (
                    CollectionColumnType::Float,
                    display_name.clone(),
                    unit.clone(),
                    None,
                ),
            };
            let entry = metadata_columns.entry(name.clone()).or_insert_with(|| {
                (
                    data_type,
                    display_name.clone(),
                    unit.clone(),
                    Default::default(),
                    false,
                )
            });
            if entry.0 != data_type {
                return Err(format!("image metadata {name:?} has inconsistent types"));
            }
            if entry.2.is_some() && unit.is_some() && entry.2 != unit {
                return Err(format!("image metadata {name:?} has inconsistent units"));
            }
            if let Some(category) = category {
                entry.3.insert(category);
            }
        }
    }
    for (name, (data_type, display_name, unit, categories, _)) in metadata_columns {
        if columns.iter().any(|column| column.name == name) {
            return Err(format!(
                "image metadata column {name:?} collides with an observation column"
            ));
        }
        let nullable = source_manifests
            .iter()
            .any(|source| !source.image_metadata.contains_key(&name));
        columns.push(CollectionColumn {
            name,
            data_type,
            role: CollectionColumnRole::ImageMetadata,
            scope: newvolim_protocol::CollectionColumnScope::Dataset,
            display_name,
            unit,
            nullable,
            categories: categories.into_iter().collect(),
        });
    }
    let (
        embedding_algorithm,
        embedding_parameters,
        embedding_seed,
        embedding_diagnostics,
        normalization,
    ) = match &computed_embedding {
        Some(computed) => (
            Some(computed.algorithm.clone()),
            Some(computed.parameters.clone()),
            computed.random_seed,
            Some(CollectionEmbeddingDiagnostics {
                explained_variance_ratio: computed.result.explained_variance_ratio.clone(),
                preprocessing_only: computed.algorithm == "umap",
            }),
            Some(json!({
                "method": "zScoreSampleVariance",
                "means": &computed.result.preprocessing.means,
                "scales": &computed.result.preprocessing.scales,
                "constantColumns": &computed.result.preprocessing.constant_columns,
            })),
        ),
        None => (
            payload.embedding.algorithm.clone(),
            payload.embedding.parameters.clone(),
            payload.embedding.random_seed,
            None,
            None,
        ),
    };
    let collection = CollectionManifest {
        schema_version: newvolim_protocol::COLLECTION_MANIFEST_VERSION,
        id: payload.collection_id.clone(),
        display_name: payload.display_name,
        observation_count: total_rows,
        sources: source_manifests,
        columns,
        embeddings: vec![CollectionEmbedding {
            id: payload.embedding.id,
            display_name: payload.embedding.display_name,
            coordinate_columns: [
                Some(payload.embedding.x_column),
                Some(payload.embedding.y_column),
                payload.embedding.z_column,
            ]
            .into_iter()
            .flatten()
            .chain(payload.embedding.additional_columns)
            .collect(),
            algorithm: embedding_algorithm,
            parameters: embedding_parameters,
            random_seed: embedding_seed,
            diagnostics: embedding_diagnostics,
        }],
        display_recipes: payload.display_recipes,
        dataset_display_recipes: payload.dataset_display_recipes,
        vector_store: None,
        provenance: CollectionProvenance {
            producing_job_id: Some(manifest.id.clone()),
            feature_model_id: None,
            feature_model_revision: None,
            normalization,
            created_at_ms: now_ms(),
        },
    };
    collection.validate()?;
    artifact_plan
        .publish_manifest(&collection)
        .map_err(|error| error.to_string())?;
    write_json_atomic(
        &job_dir.join("result.json"),
        &json!({
            "kind":"analysisCollection",
            "collectionId":collection.id.0,
            "observations":collection.observation_count,
            "viewerLinks":[{"label":"Open analysis in ROZT","datasetId":"","collectionId":collection.id.0}],
            "provenance":{"jobId":manifest.id,"definition":manifest.definition_id}
        }),
    )?;
    write_json_atomic(
        &job_dir.join("launch/terminal.json"),
        &json!({"atMs":now_ms(),"outcome":"succeeded","exitCode":0}),
    )?;
    Ok(())
}

fn read_table_f64(
    reader: &ngff_object_table::TableReader,
    column: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<f64>, String> {
    use ngff_object_table::DType;
    let dtype = reader
        .spec()
        .columns
        .iter()
        .find(|candidate| candidate.name == column)
        .ok_or_else(|| format!("object table lacks column {column:?}"))?
        .dtype;
    macro_rules! convert {
        ($method:ident) => {
            reader
                .$method(column, range)
                .map(|values| values.into_iter().map(|value| value as f64).collect())
                .map_err(|error| error.to_string())
        };
    }
    match dtype {
        DType::U8 => convert!(read_u8),
        DType::U16 => convert!(read_u16),
        DType::U32 => convert!(read_u32),
        DType::U64 => convert!(read_u64),
        DType::I32 => convert!(read_i32),
        DType::I64 => convert!(read_i64),
        DType::F32 => convert!(read_f32),
        DType::F64 => reader
            .read_f64(column, range)
            .map_err(|error| error.to_string()),
    }
}

fn read_table_u64(
    reader: &ngff_object_table::TableReader,
    column: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<u64>, String> {
    use ngff_object_table::DType;
    let dtype = reader
        .spec()
        .columns
        .iter()
        .find(|candidate| candidate.name == column)
        .ok_or_else(|| format!("object table lacks column {column:?}"))?
        .dtype;
    let invalid = || format!("object identity column {column:?} is not an unsigned integer");
    match dtype {
        DType::U8 => reader
            .read_u8(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U16 => reader
            .read_u16(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U32 => reader
            .read_u32(column, range)
            .map(|values| values.into_iter().map(u64::from).collect()),
        DType::U64 => reader.read_u64(column, range),
        DType::I32 => reader.read_i32(column, range).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value).map_err(|_| ngff_object_table::Error::Invalid(invalid()))
                })
                .collect()
        }),
        DType::I64 => reader.read_i64(column, range).and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    u64::try_from(value).map_err(|_| ngff_object_table::Error::Invalid(invalid()))
                })
                .collect()
        }),
        DType::F32 | DType::F64 => {
            return Err(invalid());
        }
    }
    .map_err(|error| error.to_string())
}
