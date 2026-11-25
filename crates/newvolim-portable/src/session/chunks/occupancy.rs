//! Which chunks of a source level exist on disk.
//!
//! An absent Zarr chunk holds the array's fill value. When that value is zero, absent chunks are
//! empty for every renderer: nothing needs to be requested, decoded, uploaded or drawn. Sparse
//! layouts (one tissue piece in a whole-organ canvas) have ~98 % absent chunks, so planning
//! against the stored chunk set instead of the full grid makes cost follow the content.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use newvolim_protocol::{ChannelChunkOccupancy, SourceChunkOccupancy};

use super::super::open::{LocalChunkKeyEncoding, LocalOmeZarrSource};

/// Stored chunk coordinates (array order) of one array, or `None` when occupancy cannot be
/// trusted (sharded storage, non-zero or unknown fill value, unreadable metadata).
type StoredChunks = Option<Arc<Vec<Vec<u64>>>>;

fn listing_cache() -> &'static Mutex<HashMap<(String, String, String), StoredChunks>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String, String), StoredChunks>>> =
        OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Occupancy of `source` (one level, one timepoint) for the given channels. `revision` is the
/// dataset's source revision: a republished dataset is listed again.
pub fn chunk_occupancy(
    source: &LocalOmeZarrSource,
    source_indices: &[u32],
    revision: &str,
) -> Option<SourceChunkOccupancy> {
    let key = (
        source.root.clone(),
        source.array_path.clone(),
        revision.to_owned(),
    );
    let stored = {
        let cached = listing_cache().lock().ok()?.get(&key).cloned();
        match cached {
            Some(stored) => stored,
            None => {
                let stored = list_stored_chunks(source).map(Arc::new);
                if let Ok(mut cache) = listing_cache().lock() {
                    if cache.len() > 4096 {
                        cache.clear();
                    }
                    cache.insert(key, stored.clone());
                }
                stored
            }
        }
    }?;
    let counts: [u64; 3] = std::array::from_fn(|axis| {
        source
            .spatial_shape(axis)
            .div_ceil(source.spatial_chunk_shape(axis).max(1))
    });
    let total = usize::try_from(counts.iter().product::<u64>()).ok()?;
    let channels = source_indices
        .iter()
        .map(|&source_index| {
            let mut present = vec![0_u32; total.div_ceil(32)];
            let mut bounds: Option<[[u32; 3]; 2]> = None;
            for coordinates in stored.iter() {
                if let Some(axis) = source.channel_axis {
                    if coordinates.get(axis as usize) != Some(&u64::from(source_index)) {
                        continue;
                    }
                }
                if let Some(axis) = source.time_axis {
                    if coordinates.get(axis as usize) != Some(&u64::from(source.timepoint)) {
                        continue;
                    }
                }
                let xyz: [u64; 3] = std::array::from_fn(|xyz| {
                    source
                        .spatial_axis(xyz)
                        .and_then(|axis| coordinates.get(axis))
                        .copied()
                        .unwrap_or(0)
                });
                if (0..3).any(|axis| xyz[axis] >= counts[axis]) {
                    continue;
                }
                let index = (xyz[0] + counts[0] * (xyz[1] + counts[1] * xyz[2])) as usize;
                present[index / 32] |= 1 << (index % 32);
                let xyz = xyz.map(|value| value as u32);
                bounds = Some(match bounds {
                    None => [xyz, xyz],
                    Some([low, high]) => [
                        std::array::from_fn(|axis| low[axis].min(xyz[axis])),
                        std::array::from_fn(|axis| high[axis].max(xyz[axis])),
                    ],
                });
            }
            ChannelChunkOccupancy {
                source_index,
                present,
                bounds,
            }
        })
        .collect();
    Some(SourceChunkOccupancy {
        counts_xyz: counts.map(|value| value as u32),
        channels,
    })
}

/// Array-order coordinates of every stored chunk, from a directory listing.
fn list_stored_chunks(source: &LocalOmeZarrSource) -> Option<Vec<Vec<u64>>> {
    let array = Path::new(&source.root).join(&source.array_path);
    if !zero_fill_unsharded(&array)? {
        return None;
    }
    let dims = source.shape.len();
    let mut stored = Vec::new();
    match source.chunk_key_encoding {
        LocalChunkKeyEncoding::V2Dot => {
            for entry in std::fs::read_dir(&array).ok()? {
                let name = entry.ok()?.file_name();
                let Some(name) = name.to_str() else { continue };
                if let Some(coordinates) = parse_key(name.split('.'), dims) {
                    stored.push(coordinates);
                }
            }
        }
        LocalChunkKeyEncoding::V2Slash => walk(&array, dims, &mut Vec::new(), &mut stored)?,
        LocalChunkKeyEncoding::V3Slash => {
            let chunks = array.join("c");
            if chunks.is_dir() {
                walk(&chunks, dims, &mut Vec::new(), &mut stored)?;
            }
        }
    }
    Some(stored)
}

fn parse_key<'a>(parts: impl Iterator<Item = &'a str>, dims: usize) -> Option<Vec<u64>> {
    let coordinates = parts
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    (coordinates.len() == dims).then_some(coordinates)
}

/// Nested `a/b/.../z` chunk files below `directory`; non-numeric entries are ignored.
fn walk(
    directory: &Path,
    dims: usize,
    prefix: &mut Vec<u64>,
    stored: &mut Vec<Vec<u64>>,
) -> Option<()> {
    for entry in std::fs::read_dir(directory).ok()? {
        let entry = entry.ok()?;
        let Some(component) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        prefix.push(component);
        let file_type = entry.file_type().ok()?;
        if prefix.len() == dims {
            if file_type.is_file() || file_type.is_symlink() {
                stored.push(prefix.clone());
            }
        } else if file_type.is_dir() || file_type.is_symlink() {
            walk(&entry.path(), dims, prefix, stored)?;
        }
        prefix.pop();
    }
    Some(())
}

/// Whether absent chunks of this array read as zero and every stored chunk is one file.
fn zero_fill_unsharded(array: &Path) -> Option<bool> {
    let (document, v3) = match std::fs::read(array.join("zarr.json")) {
        Ok(bytes) => (
            serde_json::from_slice::<serde_json::Value>(&bytes).ok()?,
            true,
        ),
        Err(_) => (
            serde_json::from_slice::<serde_json::Value>(
                &std::fs::read(array.join(".zarray")).ok()?,
            )
            .ok()?,
            false,
        ),
    };
    let zero = match document.get("fill_value") {
        Some(serde_json::Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(serde_json::Value::Bool(value)) => !value,
        Some(serde_json::Value::String(value)) => matches!(value.as_str(), "0" | "0.0"),
        _ => false,
    };
    let sharded = v3
        && document
            .get("codecs")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|codecs| {
                codecs.iter().any(|codec| {
                    codec.get("name").and_then(serde_json::Value::as_str)
                        == Some("sharding_indexed")
                })
            });
    let v3_default_key = !v3
        || document
            .get("chunk_key_encoding")
            .and_then(|encoding| encoding.get("name"))
            .and_then(serde_json::Value::as_str)
            .is_none_or(|name| name == "default");
    Some(zero && !sharded && v3_default_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_marks_only_stored_chunks_of_the_channel() {
        let directory = tempfile::tempdir().unwrap();
        let array = directory.path().join("0");
        std::fs::create_dir_all(&array).unwrap();
        std::fs::write(
            array.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","fill_value":0,"codecs":[{"name":"bytes"}]}"#,
        )
        .unwrap();
        for key in ["0/1/0/1/2", "0/0/0/0/0", "0/1/1/0/1"] {
            let path = array.join("c").join(key);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let source = LocalOmeZarrSource {
            root: directory.path().display().to_string(),
            multiscale_index: 0,
            level: 0,
            array_path: "0".into(),
            axes: ["t", "c", "z", "y", "x"].map(String::from).to_vec(),
            shape: vec![1, 2, 4, 4, 6],
            chunk_shape: vec![1, 1, 2, 2, 2],
            dtype: "uint16".into(),
            chunk_key_encoding: LocalChunkKeyEncoding::V3Slash,
            spatial_axes_xyz: [4, 3, 2],
            channel_axis: Some(1),
            time_axis: Some(0),
            timepoint: 0,
        };
        let occupancy = chunk_occupancy(&source, &[0, 1], "rev").unwrap();
        assert_eq!(occupancy.counts_xyz, [3, 2, 2]);
        assert!(occupancy.may_hold_data(0, [0, 0, 0]));
        assert!(!occupancy.may_hold_data(0, [2, 1, 0]));
        assert!(occupancy.may_hold_data(1, [2, 1, 0]));
        assert!(occupancy.may_hold_data(1, [1, 0, 1]));
        assert!(!occupancy.may_hold_data(1, [0, 0, 0]));
        assert_eq!(occupancy.channels[1].bounds, Some([[1, 0, 0], [2, 1, 1]]));
        assert!(!occupancy.may_intersect(0, [0, 0, 1], [2, 1, 1]));
        // A non-zero fill value makes occupancy unknown.
        std::fs::write(
            array.join("zarr.json"),
            r#"{"zarr_format":3,"node_type":"array","fill_value":7,"codecs":[{"name":"bytes"}]}"#,
        )
        .unwrap();
        assert!(chunk_occupancy(&source, &[0], "rev2").is_none());
    }
}
