//! Collection feature-matrix decoding and PCA/UMAP computation.

use super::{collection_io::read_table_f64, *};

pub(super) struct ComputedCollectionEmbedding {
    pub(super) result: EmbeddingResult,
    pub(super) algorithm: String,
    pub(super) parameters: serde_json::Value,
    pub(super) random_seed: Option<u64>,
}

pub(super) fn compute_collection_embedding(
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
            let n_neighbors = usize::try_from(*n_neighbors)
                .map_err(|_| "UMAP neighbor count exceeds this platform")?;
            let epochs = epochs
                .map(usize::try_from)
                .transpose()
                .map_err(|_| "UMAP epoch count exceeds this platform")?;
            let pca_dimensions = usize::try_from(*pca_dimensions)
                .map_err(|_| "UMAP PCA dimension count exceeds this platform")?;
            let options = UmapOptions {
                dimensions,
                n_neighbors,
                min_dist: *min_dist,
                spread: *spread,
                epochs,
                pca_dimensions,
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
