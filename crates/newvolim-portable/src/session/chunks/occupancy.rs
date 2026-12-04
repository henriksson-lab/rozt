//! Which chunks of a source level exist on disk.
//!
//! An absent Zarr chunk holds the array's fill value. When that value is zero, absent chunks are
//! empty for every renderer: nothing needs to be requested, decoded, uploaded or drawn. Sparse
//! layouts (one tissue piece in a whole-organ canvas) have ~98 % absent chunks, so planning
//! against the stored chunk set instead of the full grid makes cost follow the content.
//!
//! A sharded (`sharding_indexed`) array is addressed by its inner chunks. An inner chunk is
//! stored when its shard file exists and the shard index does not mark it empty; indexes are
//! read for up to [`MAX_SHARD_INDEX_READS`] shards per level (a few seconds over NFS), beyond
//! that every inner chunk of a stored shard counts as stored.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use newvolim_protocol::{ChannelChunkOccupancy, SourceChunkOccupancy};

use super::super::open::{LocalChunkKeyEncoding, LocalOmeZarrSource};

/// Stored chunk coordinates (array order; inner chunks of a sharded array) of one array, or
/// `None` when occupancy cannot be trusted (non-zero or unknown fill value, unreadable or
/// unsupported metadata).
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

/// Array-order coordinates of every stored chunk, from a directory listing (and, for a sharded
/// array, its shard indexes).
fn list_stored_chunks(source: &LocalOmeZarrSource) -> Option<Vec<Vec<u64>>> {
    let array = Path::new(&source.root).join(&source.array_path);
    let layout = zero_fill_layout(&array)?;
    let (shards, unit_shape) = match layout {
        StorageLayout::Unsupported => return None,
        StorageLayout::Unsharded(chunk_shape) => (None, chunk_shape),
        StorageLayout::Sharded(sharding) => {
            let inner_shape = sharding.inner_shape.clone();
            (Some(sharding), inner_shape)
        }
    };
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
    let stored = match shards {
        None => stored,
        Some(sharding) => sharding.stored_inner_chunks(&array.join("c"), &stored),
    };
    to_read_chunks(stored, &unit_shape, &source.chunk_shape, &source.shape)
}

/// Stored units (chunks, or inner chunks of a sharded array) as coordinates of the planner's
/// read chunks, which may be narrower: the read unit holds one channel and one timepoint even
/// where a stored unit holds several. `None` if the read chunk does not tile the stored unit.
fn to_read_chunks(
    stored: Vec<Vec<u64>>,
    unit_shape: &[u64],
    read_shape: &[u64],
    shape: &[u64],
) -> Option<Vec<Vec<u64>>> {
    if unit_shape.len() != read_shape.len() || read_shape.len() != shape.len() {
        return None;
    }
    if unit_shape == read_shape {
        return Some(stored);
    }
    let factors = unit_shape
        .iter()
        .zip(read_shape)
        .map(|(unit, read)| (*read > 0 && unit % read == 0).then(|| unit / read))
        .collect::<Option<Vec<u64>>>()?;
    let counts = shape
        .iter()
        .zip(read_shape)
        .map(|(shape, read)| shape.div_ceil(*read))
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    for unit in stored {
        let mut expanded = vec![Vec::with_capacity(unit.len())];
        for ((coordinate, factor), count) in unit.iter().zip(&factors).zip(&counts) {
            let low = coordinate * factor;
            let high = (low + factor).min(*count);
            expanded = expanded
                .into_iter()
                .flat_map(|prefix| {
                    (low..high).map(move |value| {
                        let mut next = prefix.clone();
                        next.push(value);
                        next
                    })
                })
                .collect();
        }
        out.extend(expanded);
    }
    Some(out)
}

/// Shard indexes read per level listing; a level with more stored shards counts every inner
/// chunk of a stored shard as stored.
const MAX_SHARD_INDEX_READS: usize = 4096;
const SHARD_INDEX_READ_THREADS: usize = 16;

enum StorageLayout {
    Unsupported,
    /// One file per chunk of this shape.
    Unsharded(Vec<u64>),
    Sharded(Sharding),
}

/// The parts of a `sharding_indexed` declaration occupancy needs.
#[derive(Debug, PartialEq)]
struct Sharding {
    inner_shape: Vec<u64>,
    /// Inner chunks per shard along each axis.
    inner_per_shard: Vec<u64>,
    /// How to read the index; `None` when its codecs are not the plain `bytes` (+ `crc32c`)
    /// form, in which case indexes are not read.
    index: Option<ShardIndexEncoding>,
}

#[derive(Debug, PartialEq)]
struct ShardIndexEncoding {
    little_endian: bool,
    checksum: bool,
    at_end: bool,
}

impl Sharding {
    fn from_metadata(document: &serde_json::Value) -> Option<Self> {
        let codec = document.get("codecs")?.as_array()?.first()?;
        if codec.get("name")?.as_str()? != "sharding_indexed" {
            return None;
        }
        let configuration = codec.get("configuration")?;
        let shape = |value: Option<&serde_json::Value>| -> Option<Vec<u64>> {
            value?
                .as_array()?
                .iter()
                .map(serde_json::Value::as_u64)
                .collect()
        };
        let inner_shape = shape(configuration.get("chunk_shape"))?;
        let shard_shape = shape(
            document
                .get("chunk_grid")
                .and_then(|grid| grid.get("configuration"))
                .and_then(|grid| grid.get("chunk_shape")),
        )?;
        if inner_shape.len() != shard_shape.len()
            || inner_shape
                .iter()
                .zip(&shard_shape)
                .any(|(inner, shard)| *inner == 0 || shard % inner != 0)
        {
            return None;
        }
        let inner_per_shard = shard_shape
            .iter()
            .zip(&inner_shape)
            .map(|(shard, inner)| shard / inner)
            .collect();
        let index_codecs = configuration
            .get("index_codecs")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let name = |codec: &serde_json::Value| {
            codec
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let index = match index_codecs.as_slice() {
            [bytes, rest @ ..]
                if name(bytes).as_deref() == Some("bytes")
                    && (rest.is_empty()
                        || (rest.len() == 1 && name(&rest[0]).as_deref() == Some("crc32c"))) =>
            {
                Some(ShardIndexEncoding {
                    little_endian: bytes
                        .get("configuration")
                        .and_then(|c| c.get("endian"))
                        .and_then(serde_json::Value::as_str)
                        != Some("big"),
                    checksum: !rest.is_empty(),
                    at_end: configuration
                        .get("index_location")
                        .and_then(serde_json::Value::as_str)
                        != Some("start"),
                })
            }
            _ => None,
        };
        Some(Self {
            inner_shape,
            inner_per_shard,
            index,
        })
    }

    fn inner_chunks_per_shard(&self) -> usize {
        self.inner_per_shard.iter().product::<u64>() as usize
    }

    /// Per inner chunk (C order within the shard), whether the shard index holds data for it.
    /// `None` when the index cannot be read or does not verify.
    fn read_index(&self, shard_file: &Path) -> Option<Vec<bool>> {
        use std::io::{Read, Seek, SeekFrom};
        let encoding = self.index.as_ref()?;
        let count = self.inner_chunks_per_shard();
        let length = count * 16 + if encoding.checksum { 4 } else { 0 };
        let mut file = std::fs::File::open(shard_file).ok()?;
        if encoding.at_end {
            file.seek(SeekFrom::End(-(length as i64))).ok()?;
        }
        let mut encoded = vec![0_u8; length];
        file.read_exact(&mut encoded).ok()?;
        let (index, checksum) = encoded.split_at(count * 16);
        if encoding.checksum && crc32c::crc32c(index).to_le_bytes() != checksum {
            return None;
        }
        let word = |bytes: &[u8]| {
            let bytes: [u8; 8] = bytes.try_into().unwrap();
            if encoding.little_endian {
                u64::from_le_bytes(bytes)
            } else {
                u64::from_be_bytes(bytes)
            }
        };
        Some(
            index
                .chunks_exact(16)
                .map(|entry| !(word(&entry[..8]) == u64::MAX && word(&entry[8..]) == u64::MAX))
                .collect(),
        )
    }

    /// Inner chunk coordinates held by the given stored shards (below `chunks`, the `c` key
    /// directory).
    fn stored_inner_chunks(&self, chunks: &Path, shards: &[Vec<u64>]) -> Vec<Vec<u64>> {
        let read_indexes = self.index.is_some() && shards.len() <= MAX_SHARD_INDEX_READS;
        let masks: Vec<Option<Vec<bool>>> = if read_indexes {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let mut masks = vec![None; shards.len()];
            let results = std::thread::scope(|scope| {
                let workers = (0..SHARD_INDEX_READ_THREADS.min(shards.len()))
                    .map(|_| {
                        scope.spawn(|| {
                            let mut out = Vec::new();
                            loop {
                                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(shard) = shards.get(i) else { break };
                                let file = shard
                                    .iter()
                                    .fold(chunks.to_path_buf(), |path, c| path.join(c.to_string()));
                                out.push((i, self.read_index(&file)));
                            }
                            out
                        })
                    })
                    .collect::<Vec<_>>();
                workers
                    .into_iter()
                    .flat_map(|worker| worker.join().unwrap_or_default())
                    .collect::<Vec<_>>()
            });
            for (i, mask) in results {
                masks[i] = mask;
            }
            masks
        } else {
            vec![None; shards.len()]
        };
        let within_all = self
            .inner_per_shard
            .iter()
            .map(|&n| 0..n)
            .fold(vec![Vec::new()], |prefixes, range| {
                prefixes
                    .into_iter()
                    .flat_map(|prefix| {
                        range.clone().map(move |i| {
                            let mut next = prefix.clone();
                            next.push(i);
                            next
                        })
                    })
                    .collect()
            });
        let mut stored = Vec::new();
        for (shard, mask) in shards.iter().zip(masks) {
            for (position, within) in within_all.iter().enumerate() {
                if mask.as_ref().is_some_and(|mask| !mask[position]) {
                    continue;
                }
                stored.push(
                    shard
                        .iter()
                        .zip(within)
                        .zip(&self.inner_per_shard)
                        .map(|((shard, within), n)| shard * n + within)
                        .collect(),
                );
            }
        }
        stored
    }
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

/// How chunks of this array are stored, if absent chunks read as zero and keys use the default
/// encoding; `None` when the metadata cannot be read.
fn zero_fill_layout(array: &Path) -> Option<StorageLayout> {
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
    let chunk_shape = if v3 {
        document
            .get("chunk_grid")
            .and_then(|grid| grid.get("configuration"))
            .and_then(|grid| grid.get("chunk_shape"))
    } else {
        document.get("chunks")
    }
    .and_then(serde_json::Value::as_array)
    .and_then(|shape| {
        shape
            .iter()
            .map(serde_json::Value::as_u64)
            .collect::<Option<Vec<u64>>>()
    });
    Some(if !zero || !v3_default_key {
        StorageLayout::Unsupported
    } else if !sharded {
        chunk_shape.map_or(StorageLayout::Unsupported, StorageLayout::Unsharded)
    } else {
        // Sharding must be the array-to-bytes codec addressing array coordinates.
        Sharding::from_metadata(&document).map_or(StorageLayout::Unsupported, StorageLayout::Sharded)
    })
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
            r#"{"zarr_format":3,"node_type":"array","fill_value":0,"chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,2,2,2]}},"codecs":[{"name":"bytes"}]}"#,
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
            r#"{"zarr_format":3,"node_type":"array","fill_value":7,"chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,1,2,2,2]}},"codecs":[{"name":"bytes"}]}"#,
        )
        .unwrap();
        assert!(chunk_occupancy(&source, &[0], "rev2").is_none());
    }

    /// Sharded storage: inner chunks are stored when their shard exists and the shard index
    /// holds them; a shard spanning several channels marks each channel separately.
    #[test]
    fn sharded_listing_marks_inner_chunks_the_shard_index_holds() {
        use zarrs::array::codec::array_to_bytes::sharding::ShardingCodecBuilder;
        use zarrs::array::{ArrayBuilder, DataType, FillValue};
        use zarrs::array_subset::ArraySubset;

        let directory = tempfile::tempdir().unwrap();
        // TCZYX [1, 2, 4, 8, 8]: shards [1, 2, 4, 4, 4] hold inner chunks [1, 1, 2, 2, 2].
        let shape = [1u64, 2, 4, 8, 8];
        {
            let store = std::sync::Arc::new(
                zarrs::filesystem::FilesystemStore::new(directory.path()).unwrap(),
            );
            let sharding =
                ShardingCodecBuilder::new(vec![1u64, 1, 2, 2, 2].try_into().unwrap()).build();
            let array = ArrayBuilder::new(
                shape.to_vec(),
                DataType::UInt16,
                vec![1u64, 2, 4, 4, 4].try_into().unwrap(),
                FillValue::from(0u16),
            )
            .array_to_bytes_codec(std::sync::Arc::new(sharding))
            .build(store, "/0")
            .unwrap();
            array.store_metadata().unwrap();
            // Data: channel 1 voxel (z1, y0, x5) and channel 0 voxel (z3, y6, x1).
            let mut data = vec![0u16; shape.iter().product::<u64>() as usize];
            let at = |c: u64, z: u64, y: u64, x: u64| (((c * 4 + z) * 8 + y) * 8 + x) as usize;
            data[at(1, 1, 0, 5)] = 9;
            data[at(0, 3, 6, 1)] = 9;
            array
                .store_array_subset_elements(&ArraySubset::new_with_shape(shape.to_vec()), &data)
                .unwrap();
        }
        let source = LocalOmeZarrSource {
            root: directory.path().display().to_string(),
            multiscale_index: 0,
            level: 0,
            array_path: "0".into(),
            axes: ["t", "c", "z", "y", "x"].map(String::from).to_vec(),
            shape: shape.to_vec(),
            chunk_shape: vec![1, 1, 2, 2, 2],
            dtype: "uint16".into(),
            chunk_key_encoding: LocalChunkKeyEncoding::V3Slash,
            spatial_axes_xyz: [4, 3, 2],
            channel_axis: Some(1),
            time_axis: Some(0),
            timepoint: 0,
        };
        let occupancy = chunk_occupancy(&source, &[0, 1], "rev").unwrap();
        assert_eq!(occupancy.counts_xyz, [4, 4, 2]);
        let stored = |channel: u32| {
            let mut out = Vec::new();
            for z in 0..2 {
                for y in 0..4 {
                    for x in 0..4 {
                        if occupancy.may_hold_data(channel, [x, y, z]) {
                            out.push([x, y, z]);
                        }
                    }
                }
            }
            out
        };
        assert_eq!(stored(1), vec![[2, 0, 0]]);
        assert_eq!(stored(0), vec![[0, 3, 1]]);
        // A read chunk that does not tile the inner chunks leaves occupancy unknown.
        let mut misaligned = source.clone();
        misaligned.chunk_shape = vec![1, 1, 4, 4, 4];
        assert!(chunk_occupancy(&misaligned, &[0], "rev2").is_none());
    }

    /// A stored chunk holding several channels marks each of its channels' read chunks.
    #[test]
    fn multi_channel_chunks_mark_every_channel_they_hold() {
        let stored = vec![vec![0, 0, 1, 0, 0]];
        let read = to_read_chunks(stored, &[1, 3, 2, 2, 2], &[1, 1, 2, 2, 2], &[1, 3, 4, 2, 2])
            .unwrap();
        assert_eq!(
            read,
            vec![vec![0, 0, 1, 0, 0], vec![0, 1, 1, 0, 0], vec![0, 2, 1, 0, 0]]
        );
        assert!(to_read_chunks(vec![], &[1, 3, 2, 2, 2], &[1, 2, 2, 2, 2], &[1, 3, 4, 2, 2]).is_none());
    }
}
