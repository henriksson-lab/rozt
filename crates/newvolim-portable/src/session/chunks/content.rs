//! Session-free access to one dataset's source array at one pyramid level.
//!
//! The content-addressed chunk route names pixels by dataset, content revision, level, channel,
//! array timepoint and chunk only. It must not depend on which view session, layer instance or
//! publication counter asked for them, so it resolves the array from the dataset root directly.
//! Addressing, admission and decoding share the helpers used by layer reads, including the decoded
//! cache identity, so a layer read and a content read of one array share decoded blocks.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use newvolim_io::read_dataset_metadata;

use super::model::{native_chunk_scalar, source_chunk_address};
use super::session::{read_native_chunks_cached, source_transport_budget};
use super::{ChunkTransportBudget, DatasetPixels, LocalChunkAddress, NativeChunkScalar};
use crate::session::{model::SessionError, open::LocalOmeZarrSource};

/// One dataset's source array at one level and array timepoint, bound to the cache revision that
/// keys its decoded blocks.
#[derive(Clone, Debug)]
pub struct DatasetLevelContent {
    root: PathBuf,
    source: LocalOmeZarrSource,
    cache_revision: String,
}

impl DatasetLevelContent {
    /// Resolve `level` of the dataset at `root`. `cache_revision` is the server's full source
    /// revision for that dataset (the same string layer reads use), so decoded blocks are shared
    /// with them. Level metadata is cached per canonical root, level and revision.
    pub fn open(
        root: &Path,
        level: u32,
        timepoint: u32,
        cache_revision: &str,
    ) -> Result<Self, SessionError> {
        if cache_revision.trim().is_empty() {
            return Err(SessionError::LayerSource(
                "content reads require a non-empty source revision".into(),
            ));
        }
        let root = root
            .canonicalize()
            .map_err(|error| SessionError::LayerSource(format!("dataset root: {error}")))?;
        let mut source = cached_level_source(&root, level, cache_revision)?;
        match source.time_axis {
            Some(axis) => {
                let count = source.shape[axis as usize];
                if u64::from(timepoint) >= count {
                    return Err(SessionError::LayerSource(format!(
                        "timepoint {timepoint} is outside the source's {count} timepoint(s)"
                    )));
                }
            }
            None if timepoint != 0 => {
                return Err(SessionError::LayerSource(format!(
                    "timepoint {timepoint} requested from a source without a T axis"
                )));
            }
            None => {}
        }
        source.timepoint = timepoint;
        Ok(Self {
            root,
            source,
            cache_revision: cache_revision.to_owned(),
        })
    }

    pub fn source(&self) -> &LocalOmeZarrSource {
        &self.source
    }

    pub fn channel_count(&self) -> u64 {
        self.source
            .channel_axis
            .map_or(1, |axis| self.source.shape[axis as usize])
    }

    pub fn dimensions_xyz(&self) -> [u32; 3] {
        std::array::from_fn(|axis| self.source.spatial_shape(axis) as u32)
    }

    pub fn chunk_shape_xyz(&self) -> [u32; 3] {
        std::array::from_fn(|axis| self.source.spatial_chunk_shape(axis) as u32)
    }

    pub fn scalar(&self) -> Result<NativeChunkScalar, SessionError> {
        native_chunk_scalar(&self.source.dtype)
    }

    fn addresses(
        &self,
        source_index: u32,
        chunks_xyz: &[[u64; 3]],
    ) -> Result<Vec<LocalChunkAddress>, SessionError> {
        if u64::from(source_index) >= self.channel_count() {
            return Err(SessionError::LayerSource(format!(
                "channel {source_index} is outside the source's {} channel(s)",
                self.channel_count()
            )));
        }
        let counts: [u64; 3] = std::array::from_fn(|axis| {
            self.source
                .spatial_shape(axis)
                .div_ceil(self.source.spatial_chunk_shape(axis).max(1))
        });
        chunks_xyz
            .iter()
            .map(|chunk| {
                if chunk
                    .iter()
                    .zip(counts)
                    .any(|(value, count)| *value >= count)
                {
                    return Err(SessionError::LayerSource(format!(
                        "chunk {chunk:?} is outside source chunk grid {counts:?}"
                    )));
                }
                source_chunk_address(&self.source, source_index, *chunk)
            })
            .collect()
    }

    /// The same pre-IO charge as a layer read of these chunks.
    pub fn transport_budget(
        &self,
        source_index: u32,
        chunks_xyz: &[[u64; 3]],
    ) -> Result<ChunkTransportBudget, SessionError> {
        let addresses = self.addresses(source_index, chunks_xyz)?;
        source_transport_budget(&self.source, &addresses.iter().collect::<Vec<_>>())
    }

    /// Native-width X-fastest XYZ chunks, in request order, through the shared decoded cache.
    pub fn native_chunks(
        &self,
        pixels: &DatasetPixels,
        source_index: u32,
        chunks_xyz: &[[u64; 3]],
    ) -> Result<(NativeChunkScalar, Vec<Arc<Vec<u8>>>), SessionError> {
        let scalar = self.scalar()?;
        let addresses = self.addresses(source_index, chunks_xyz)?;
        let chunks = read_native_chunks_cached(
            pixels,
            &self.root,
            &self.source,
            &self.cache_revision,
            &addresses.iter().collect::<Vec<_>>(),
            scalar,
        )?;
        Ok((scalar, chunks))
    }
}

fn cached_level_source(
    root: &Path,
    level: u32,
    revision: &str,
) -> Result<LocalOmeZarrSource, SessionError> {
    type Key = (PathBuf, u32, String);
    static CACHE: OnceLock<Mutex<HashMap<Key, LocalOmeZarrSource>>> = OnceLock::new();
    let key = (root.to_path_buf(), level, revision.to_owned());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(source) = cache.lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        return Ok(source);
    }
    let metadata = read_dataset_metadata(root)?;
    let source = LocalOmeZarrSource::for_level(root, &metadata, level)?;
    if let Ok(mut cache) = cache.lock() {
        if cache.len() >= 4096 {
            cache.clear();
        }
        cache.insert(key, source.clone());
    }
    Ok(source)
}
