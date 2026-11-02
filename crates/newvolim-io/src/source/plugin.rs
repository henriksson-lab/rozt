use super::{
    DatasetSource, DatasetSourcePlugin, LocalSourcePolicy, RemoteStoreError, RemoteZarrStore,
    S3StoreError, S3ZarrStore, HTTPS_SOURCE_PLUGIN, LOCAL_SOURCE_PLUGIN, S3_SOURCE_PLUGIN,
};
use crate::{
    array::{is_normal_asset_path, parse_v3_array_info, parse_v3_root_metadata},
    ArrayInfo, DatasetAssetEntry, DatasetAssetStat, DatasetMetadata, DatasetMutationPort,
    DatasetReadError, DatasetReadPort, MAX_ROOT_METADATA_BYTES,
};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    ops::Range,
    path::Path,
};

/// Canonical read capability shared by every installed dataset transport.
///
/// Every operation carries an allocation/cardinality bound. Implementations must return
/// `Unsupported` rather than silently switching transports or broadening authority.
pub trait DatasetReadSource: DatasetReadPort {
    fn plugin(&self) -> &'static DatasetSourcePlugin;

    /// Canonical authority/root identity; credentials are deliberately excluded.
    fn authority(&self) -> String {
        self.plugin().id.as_str().to_owned()
    }
}

/// Mutation is a distinct capability. Publication APIs accepting this trait cannot receive an
/// HTTPS/S3 read source merely because it implements dataset reads.
pub trait DatasetMutationSource: DatasetReadSource + DatasetMutationPort {}

#[derive(Clone, Debug)]
pub struct LocalZarrStore {
    root: std::path::PathBuf,
    max_asset_bytes: u64,
}

impl LocalZarrStore {
    pub fn open(
        policy: &LocalSourcePolicy,
        root: impl AsRef<Path>,
        max_asset_bytes: u64,
    ) -> Result<Self, DatasetReadError> {
        if max_asset_bytes == 0 {
            return Err(DatasetReadError::InvalidBound);
        }
        let root = policy
            .authorize(root)
            .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
        Ok(Self {
            root,
            max_asset_bytes,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn from_authorized_root(
        root: std::path::PathBuf,
        max_asset_bytes: u64,
    ) -> Result<Self, DatasetReadError> {
        if max_asset_bytes == 0 {
            return Err(DatasetReadError::InvalidBound);
        }
        Ok(Self {
            root,
            max_asset_bytes,
        })
    }
}

impl DatasetReadSource for LocalZarrStore {
    fn plugin(&self) -> &'static DatasetSourcePlugin {
        &LOCAL_SOURCE_PLUGIN
    }

    fn authority(&self) -> String {
        self.root.display().to_string()
    }
}

impl DatasetReadPort for LocalZarrStore {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
        let metadata = fs::metadata(local_path(&self.root, asset)?)
            .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
        let byte_len = metadata.len();
        if byte_len > self.max_asset_bytes {
            return Err(DatasetReadError::TooLarge {
                requested: byte_len,
                limit: self.max_asset_bytes,
            });
        }
        Ok(DatasetAssetStat {
            byte_len,
            revision: local_metadata_revision(&metadata),
        })
    }

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError> {
        let len = checked_range(range.clone(), max_bytes.min(self.max_asset_bytes))?;
        let mut file = fs::File::open(local_path(&self.root, asset)?)
            .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
        file.seek(SeekFrom::Start(range.start))
            .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
        let mut bytes = vec![0; len];
        file.read_exact(&mut bytes)
            .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
        Ok(bytes)
    }

    fn list(
        &self,
        prefix: &str,
        max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
        list_local(&self.root, prefix, max_entries)
    }
}

fn checked_range(range: Range<u64>, max_bytes: u64) -> Result<usize, DatasetReadError> {
    if max_bytes == 0 {
        return Err(DatasetReadError::InvalidBound);
    }
    let len = range
        .end
        .checked_sub(range.start)
        .ok_or(DatasetReadError::InvalidRange {
            start: range.start,
            end: range.end,
        })?;
    if len > max_bytes {
        return Err(DatasetReadError::TooLarge {
            requested: len,
            limit: max_bytes,
        });
    }
    usize::try_from(len).map_err(|_| DatasetReadError::TooLarge {
        requested: len,
        limit: max_bytes,
    })
}

fn validate_asset(asset: &str) -> Result<(), DatasetReadError> {
    if is_normal_asset_path(asset) {
        Ok(())
    } else {
        Err(DatasetReadError::InvalidAssetPath(asset.to_owned()))
    }
}

fn local_path(root: &Path, asset: &str) -> Result<std::path::PathBuf, DatasetReadError> {
    validate_asset(asset)?;
    let root = root
        .canonicalize()
        .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
    let joined = root.join(asset);
    let path = joined.canonicalize().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            DatasetReadError::NotFound(asset.to_owned())
        } else {
            DatasetReadError::Backend(error.to_string())
        }
    })?;
    if !path.starts_with(&root) {
        return Err(DatasetReadError::InvalidAssetPath(asset.to_owned()));
    }
    Ok(path)
}

fn local_metadata_revision(metadata: &fs::Metadata) -> Option<String> {
    metadata.modified().ok().and_then(|modified| {
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|age| format!("mtime-ns:{};len:{}", age.as_nanos(), metadata.len()))
    })
}

impl DatasetReadSource for DatasetSource {
    fn plugin(&self) -> &'static DatasetSourcePlugin {
        match self {
            Self::Local(_) => &LOCAL_SOURCE_PLUGIN,
            Self::Https(_) => &HTTPS_SOURCE_PLUGIN,
            Self::S3(_) => &S3_SOURCE_PLUGIN,
        }
    }

    fn authority(&self) -> String {
        match self {
            Self::Local(store) => store.authority(),
            Self::Https(store) => store.authority(),
            Self::S3(store) => store.authority(),
        }
    }
}

impl DatasetReadPort for DatasetSource {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
        match self {
            Self::Local(store) => store.stat(asset),
            Self::Https(store) => store.stat(asset),
            Self::S3(store) => store.stat(asset),
        }
    }

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError> {
        checked_range(range.clone(), max_bytes)?;
        validate_asset(asset)?;
        match self {
            Self::Local(store) => store.read_range(asset, range, max_bytes),
            Self::Https(store) => store.read_range(asset, range, max_bytes),
            Self::S3(store) => store.read_range(asset, range, max_bytes),
        }
    }

    fn list(
        &self,
        prefix: &str,
        max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
        if max_entries == 0 {
            return Err(DatasetReadError::InvalidBound);
        }
        match self {
            Self::Local(store) => store.list(prefix, max_entries),
            Self::Https(store) => store.list(prefix, max_entries),
            Self::S3(store) => store.list(prefix, max_entries),
        }
    }
}

impl DatasetReadSource for RemoteZarrStore {
    fn plugin(&self) -> &'static DatasetSourcePlugin {
        &HTTPS_SOURCE_PLUGIN
    }

    fn authority(&self) -> String {
        self.authority()
    }
}

impl DatasetReadPort for RemoteZarrStore {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
        self.stat_asset(asset).map_err(remote_error)
    }

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError> {
        checked_range(range.clone(), max_bytes)?;
        self.read_asset_range(asset, range, max_bytes)
            .map_err(remote_error)
    }

    fn list(
        &self,
        _prefix: &str,
        _max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
        Err(DatasetReadError::Unsupported {
            provider: HTTPS_SOURCE_PLUGIN.id,
            operation: "list",
        })
    }
}

impl DatasetReadSource for S3ZarrStore {
    fn plugin(&self) -> &'static DatasetSourcePlugin {
        &S3_SOURCE_PLUGIN
    }

    fn authority(&self) -> String {
        self.authority()
    }
}

impl DatasetReadPort for S3ZarrStore {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
        self.stat_asset(asset).map_err(s3_error)
    }

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError> {
        checked_range(range.clone(), max_bytes)?;
        self.read_asset_range(asset, range, max_bytes)
            .map_err(s3_error)
    }

    fn list(
        &self,
        _prefix: &str,
        _max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
        self.list_assets(_prefix, _max_entries).map_err(s3_error)
    }
}

#[cfg(test)]
fn slice_asset(bytes: Vec<u8>, range: Range<u64>) -> Result<Vec<u8>, DatasetReadError> {
    let start = usize::try_from(range.start).map_err(|_| DatasetReadError::InvalidRange {
        start: range.start,
        end: range.end,
    })?;
    let end = usize::try_from(range.end).map_err(|_| DatasetReadError::InvalidRange {
        start: range.start,
        end: range.end,
    })?;
    bytes
        .get(start..end)
        .map(<[u8]>::to_vec)
        .ok_or(DatasetReadError::InvalidRange {
            start: range.start,
            end: range.end,
        })
}

fn list_local(
    root: &Path,
    prefix: &str,
    max_entries: usize,
) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
    let start = if prefix.is_empty() {
        root.to_owned()
    } else {
        local_path(root, prefix)?
    };
    let canonical_root = root
        .canonicalize()
        .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
    let mut pending = vec![start];
    let mut entries = Vec::new();
    while let Some(path) = pending.pop() {
        for entry in
            fs::read_dir(path).map_err(|error| DatasetReadError::Backend(error.to_string()))?
        {
            let entry = entry.map_err(|error| DatasetReadError::Backend(error.to_string()))?;
            let metadata = entry
                .metadata()
                .map_err(|error| DatasetReadError::Backend(error.to_string()))?;
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                let relative = entry
                    .path()
                    .strip_prefix(&canonical_root)
                    .map_err(|error| DatasetReadError::Backend(error.to_string()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                entries.push(DatasetAssetEntry {
                    path: relative,
                    byte_len: metadata.len(),
                });
                if entries.len() > max_entries {
                    return Err(DatasetReadError::TooLarge {
                        requested: entries.len() as u64,
                        limit: max_entries as u64,
                    });
                }
            }
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

fn remote_error(error: RemoteStoreError) -> DatasetReadError {
    if error.is_not_found() {
        DatasetReadError::NotFound("HTTPS asset".into())
    } else {
        DatasetReadError::Backend(error.to_string())
    }
}

fn s3_error(error: S3StoreError) -> DatasetReadError {
    if error.is_not_found() {
        DatasetReadError::NotFound("S3 asset".into())
    } else {
        DatasetReadError::Backend(error.to_string())
    }
}

/// The only NGFF root interpretation path used by transport-neutral callers.
pub fn read_source_dataset_metadata(
    source: &dyn DatasetReadSource,
) -> Result<DatasetMetadata, DatasetReadError> {
    match source.read_bounded("zarr.json", MAX_ROOT_METADATA_BYTES) {
        Ok(bytes) => parse_v3_root_metadata(&bytes)
            .map_err(|error| DatasetReadError::Backend(error.to_string())),
        Err(error) if error.is_not_found() => {
            let bytes = source.read_bounded(".zattrs", MAX_ROOT_METADATA_BYTES)?;
            serde_json::from_slice(&bytes)
                .map_err(|error| DatasetReadError::Backend(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

/// The only array-metadata interpretation path used by transport-neutral callers.
pub fn read_source_array_info(
    source: &dyn DatasetReadSource,
    relative_path: &str,
) -> Result<ArrayInfo, DatasetReadError> {
    if !is_normal_asset_path(relative_path) {
        return Err(DatasetReadError::InvalidAssetPath(relative_path.to_owned()));
    }
    let v3 = format!("{relative_path}/zarr.json");
    match source.read_bounded(&v3, MAX_ROOT_METADATA_BYTES) {
        Ok(bytes) => parse_v3_array_info(&bytes)
            .map_err(|error| DatasetReadError::Backend(error.to_string())),
        Err(error) if error.is_not_found() => {
            let bytes = source
                .read_bounded(&format!("{relative_path}/.zarray"), MAX_ROOT_METADATA_BYTES)?;
            serde_json::from_slice(&bytes)
                .map_err(|error| DatasetReadError::Backend(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
