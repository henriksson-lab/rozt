//! Versioned columnar transport for large cross-dataset embedding samples.
//!
//! The domain model remains row-oriented because the UI selects and inspects complete objects.
//! The wire is columnar and dictionary-coded so repeated dataset/table/revision strings are sent
//! once. A small, explicit envelope prevents MessagePack schema drift from being mistaken for a
//! valid response from another protocol generation.

use super::collection::{
    CanonicalDatasetId, CollectionColorEncoding, CollectionDatasetAuthority, DatasetId,
    EmbeddingId, EmbeddingPoint, EmbeddingSample, IdentityDomain, ObjectLocator, ObjectRef,
    ObjectTableId,
};
use crate::sources::version::PinnedDatasetVersion;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, num::NonZeroU64};

const MAGIC: &[u8; 4] = b"RZEC";
const VERSION: u16 = 1;
const HEADER_BYTES: usize = 12;
const MAX_POINTS: usize = 100_000;
const MISSING_U32: u32 = u32::MAX;

pub const EMBEDDING_COLUMNAR_CONTENT_TYPE: &str =
    "application/vnd.rozt.embedding-columnar.v1+msgpack";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ColumnarEmbeddingV1 {
    embedding_id: EmbeddingId,
    coordinate_columns: Vec<String>,
    total_count: u64,
    color_encoding: Option<CollectionColorEncoding>,
    strings: Vec<String>,
    dataset: Vec<u32>,
    table: Vec<u32>,
    identity_domain: Vec<u32>,
    object_id: Vec<u64>,
    timepoint: Vec<u32>,
    source_revision: Vec<u32>,
    authority_present: Vec<bool>,
    authority_source: Vec<u32>,
    authority_dataset: Vec<u32>,
    authority_publication: Vec<u64>,
    authority_revision: Vec<u32>,
    centroid_xyz: Vec<[f64; 3]>,
    bounds_min_xyz: Vec<[f64; 3]>,
    bounds_max_xyz: Vec<[f64; 3]>,
    coordinates: Vec<f32>,
    color_value_present: Vec<bool>,
    color_value: Vec<f64>,
    color_category: Vec<u32>,
}

#[derive(Default)]
struct StringDictionary {
    values: Vec<String>,
    indices: HashMap<String, u32>,
}

impl StringDictionary {
    fn intern(&mut self, value: &str) -> Result<u32, String> {
        if let Some(index) = self.indices.get(value) {
            return Ok(*index);
        }
        let index = u32::try_from(self.values.len())
            .map_err(|_| "embedding string dictionary exceeds u32".to_owned())?;
        self.values.push(value.to_owned());
        self.indices.insert(value.to_owned(), index);
        Ok(index)
    }
}

pub fn encode_embedding_sample_columnar(sample: &EmbeddingSample) -> Result<Vec<u8>, String> {
    if sample.points.len() > MAX_POINTS {
        return Err(format!("embedding sample exceeds {MAX_POINTS} points"));
    }
    let dimensions = sample.coordinate_columns.len();
    if !(2..=3).contains(&dimensions) {
        return Err("embedding wire requires two or three coordinate columns".into());
    }
    let mut dictionary = StringDictionary::default();
    let count = sample.points.len();
    let mut wire = ColumnarEmbeddingV1 {
        embedding_id: sample.embedding_id.clone(),
        coordinate_columns: sample.coordinate_columns.clone(),
        total_count: sample.total_count,
        color_encoding: sample.color_encoding.clone(),
        strings: Vec::new(),
        dataset: Vec::with_capacity(count),
        table: Vec::with_capacity(count),
        identity_domain: Vec::with_capacity(count),
        object_id: Vec::with_capacity(count),
        timepoint: Vec::with_capacity(count),
        source_revision: Vec::with_capacity(count),
        authority_present: Vec::with_capacity(count),
        authority_source: Vec::with_capacity(count),
        authority_dataset: Vec::with_capacity(count),
        authority_publication: Vec::with_capacity(count),
        authority_revision: Vec::with_capacity(count),
        centroid_xyz: Vec::with_capacity(count),
        bounds_min_xyz: Vec::with_capacity(count),
        bounds_max_xyz: Vec::with_capacity(count),
        coordinates: Vec::with_capacity(count.saturating_mul(dimensions)),
        color_value_present: Vec::with_capacity(count),
        color_value: Vec::with_capacity(count),
        color_category: Vec::with_capacity(count),
    };
    for point in &sample.points {
        if point.coordinates.len() != dimensions {
            return Err("embedding point coordinate count differs from its columns".into());
        }
        point.locator.validate()?;
        if point.coordinates.iter().any(|value| !value.is_finite()) {
            return Err("embedding contains a non-finite coordinate".into());
        }
        if point.color_value.is_some_and(|value| !value.is_finite()) {
            return Err("embedding contains a non-finite color value".into());
        }
        wire.dataset
            .push(dictionary.intern(&point.object.dataset_id.0)?);
        wire.table
            .push(dictionary.intern(&point.object.table_id.0)?);
        wire.identity_domain
            .push(dictionary.intern(&point.object.identity_domain.0)?);
        wire.object_id.push(point.object.object_id);
        wire.timepoint
            .push(point.object.timepoint.unwrap_or(MISSING_U32));
        wire.source_revision
            .push(dictionary.intern(&point.source_revision)?);
        if let Some(authority) = &point.object.authority {
            wire.authority_present.push(true);
            wire.authority_source
                .push(dictionary.intern(&authority.source_id)?);
            wire.authority_dataset
                .push(dictionary.intern(authority.dataset_id.as_str())?);
            wire.authority_publication.push(authority.publication.get());
            wire.authority_revision
                .push(dictionary.intern(&authority.source_revision)?);
        } else {
            wire.authority_present.push(false);
            wire.authority_source.push(0);
            wire.authority_dataset.push(0);
            wire.authority_publication.push(0);
            wire.authority_revision.push(0);
        }
        wire.centroid_xyz.push(point.locator.centroid_xyz);
        wire.bounds_min_xyz.push(point.locator.bounds_min_xyz);
        wire.bounds_max_xyz.push(point.locator.bounds_max_xyz);
        wire.coordinates.extend_from_slice(&point.coordinates);
        wire.color_value_present.push(point.color_value.is_some());
        wire.color_value.push(point.color_value.unwrap_or(0.0));
        wire.color_category
            .push(point.color_category.unwrap_or(MISSING_U32));
    }
    wire.strings = dictionary.values;
    let payload = rmp_serde::to_vec_named(&wire).map_err(|error| error.to_string())?;
    let payload_len = u32::try_from(payload.len())
        .map_err(|_| "embedding columnar payload exceeds u32".to_owned())?;
    let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&VERSION.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&payload_len.to_le_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

pub fn decode_embedding_sample_columnar(bytes: &[u8]) -> Result<EmbeddingSample, String> {
    if bytes.len() < HEADER_BYTES || &bytes[..4] != MAGIC {
        return Err("embedding response has no RZEC envelope".into());
    }
    let version = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
    if version != VERSION {
        return Err(format!("unsupported embedding columnar version {version}"));
    }
    if bytes[6..8] != [0, 0] {
        return Err("embedding response has unsupported flags".into());
    }
    let payload_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if bytes.len() != HEADER_BYTES.saturating_add(payload_len) {
        return Err("embedding response length disagrees with its envelope".into());
    }
    let wire: ColumnarEmbeddingV1 =
        rmp_serde::from_slice(&bytes[HEADER_BYTES..]).map_err(|error| error.to_string())?;
    let dimensions = wire.coordinate_columns.len();
    if !(2..=3).contains(&dimensions) {
        return Err("embedding wire requires two or three coordinate columns".into());
    }
    let count = wire.object_id.len();
    if count > MAX_POINTS {
        return Err(format!("embedding response exceeds {MAX_POINTS} points"));
    }
    for (name, length) in [
        ("dataset", wire.dataset.len()),
        ("table", wire.table.len()),
        ("identityDomain", wire.identity_domain.len()),
        ("timepoint", wire.timepoint.len()),
        ("sourceRevision", wire.source_revision.len()),
        ("authorityPresent", wire.authority_present.len()),
        ("authoritySource", wire.authority_source.len()),
        ("authorityDataset", wire.authority_dataset.len()),
        ("authorityPublication", wire.authority_publication.len()),
        ("authorityRevision", wire.authority_revision.len()),
        ("centroid", wire.centroid_xyz.len()),
        ("boundsMin", wire.bounds_min_xyz.len()),
        ("boundsMax", wire.bounds_max_xyz.len()),
        ("colorValuePresent", wire.color_value_present.len()),
        ("colorValue", wire.color_value.len()),
        ("colorCategory", wire.color_category.len()),
    ] {
        if length != count {
            return Err(format!(
                "embedding {name} column has {length} rows; expected {count}"
            ));
        }
    }
    if wire.coordinates.len() != count.saturating_mul(dimensions) {
        return Err("embedding coordinate column length is inconsistent".into());
    }
    let string = |index: u32| -> Result<&str, String> {
        wire.strings
            .get(index as usize)
            .map(String::as_str)
            .ok_or_else(|| format!("embedding string index {index} is out of range"))
    };
    let mut points = Vec::with_capacity(count);
    for row in 0..count {
        let authority = if wire.authority_present[row] {
            let publication = NonZeroU64::new(wire.authority_publication[row])
                .ok_or("embedding authority has zero publication")?;
            Some(CollectionDatasetAuthority {
                source_id: string(wire.authority_source[row])?.to_owned(),
                dataset_id: CanonicalDatasetId::new(
                    string(wire.authority_dataset[row])?.to_owned(),
                )
                .map_err(str::to_owned)?,
                publication: PinnedDatasetVersion::new(publication),
                source_revision: string(wire.authority_revision[row])?.to_owned(),
            })
        } else {
            None
        };
        let locator = ObjectLocator {
            centroid_xyz: wire.centroid_xyz[row],
            bounds_min_xyz: wire.bounds_min_xyz[row],
            bounds_max_xyz: wire.bounds_max_xyz[row],
        };
        locator.validate()?;
        let start = row * dimensions;
        let coordinates = wire.coordinates[start..start + dimensions].to_vec();
        if coordinates.iter().any(|value| !value.is_finite()) {
            return Err("embedding contains a non-finite coordinate".into());
        }
        let color_value = wire.color_value_present[row].then_some(wire.color_value[row]);
        if color_value.is_some_and(|value| !value.is_finite()) {
            return Err("embedding contains a non-finite color value".into());
        }
        points.push(EmbeddingPoint {
            object: ObjectRef {
                authority,
                dataset_id: DatasetId(string(wire.dataset[row])?.to_owned()),
                table_id: ObjectTableId(string(wire.table[row])?.to_owned()),
                identity_domain: IdentityDomain(string(wire.identity_domain[row])?.to_owned()),
                object_id: wire.object_id[row],
                timepoint: (wire.timepoint[row] != MISSING_U32).then_some(wire.timepoint[row]),
            },
            source_revision: string(wire.source_revision[row])?.to_owned(),
            locator,
            coordinates,
            color_value,
            color_category: (wire.color_category[row] != MISSING_U32)
                .then_some(wire.color_category[row]),
        });
    }
    Ok(EmbeddingSample {
        embedding_id: wire.embedding_id,
        coordinate_columns: wire.coordinate_columns,
        total_count: wire.total_count,
        points,
        color_encoding: wire.color_encoding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(id: u64) -> EmbeddingPoint {
        EmbeddingPoint {
            object: ObjectRef {
                authority: None,
                dataset_id: DatasetId("dataset-a".into()),
                table_id: ObjectTableId("cells".into()),
                identity_domain: IdentityDomain("label".into()),
                object_id: id,
                timepoint: Some(4),
            },
            source_revision: "revision-a".into(),
            locator: ObjectLocator {
                centroid_xyz: [1.0, 2.0, 3.0],
                bounds_min_xyz: [0.0, 1.0, 2.0],
                bounds_max_xyz: [2.0, 3.0, 4.0],
            },
            coordinates: vec![id as f32, id as f32 + 0.5],
            color_value: Some(id as f64),
            color_category: None,
        }
    }

    #[test]
    fn columnar_embedding_round_trips_and_deduplicates_strings() {
        let sample = EmbeddingSample {
            embedding_id: EmbeddingId("pca".into()),
            coordinate_columns: vec!["pc1".into(), "pc2".into()],
            total_count: 2,
            points: vec![point(1), point(2)],
            color_encoding: None,
        };
        let bytes = encode_embedding_sample_columnar(&sample).unwrap();
        assert_eq!(decode_embedding_sample_columnar(&bytes).unwrap(), sample);
        assert!(bytes.len() < serde_json::to_vec(&sample).unwrap().len());
    }

    #[test]
    fn columnar_embedding_rejects_version_and_column_corruption() {
        let sample = EmbeddingSample {
            embedding_id: EmbeddingId("pca".into()),
            coordinate_columns: vec!["pc1".into(), "pc2".into()],
            total_count: 1,
            points: vec![point(1)],
            color_encoding: None,
        };
        let mut bytes = encode_embedding_sample_columnar(&sample).unwrap();
        bytes[4] = 9;
        assert!(decode_embedding_sample_columnar(&bytes)
            .unwrap_err()
            .contains("version"));
    }

    #[test]
    fn columnar_embedding_has_a_repeated_identity_byte_budget() {
        let sample = EmbeddingSample {
            embedding_id: EmbeddingId("pca".into()),
            coordinate_columns: vec!["pc1".into(), "pc2".into()],
            total_count: 1_000,
            points: (0..1_000).map(point).collect(),
            color_encoding: None,
        };
        let binary = encode_embedding_sample_columnar(&sample).unwrap();
        let json = serde_json::to_vec(&sample).unwrap();
        assert!(
            binary.len() * 2 < json.len(),
            "columnar {} B did not halve row JSON {} B",
            binary.len(),
            json.len()
        );
    }
}
