// rust-refactor: test-only
use super::*;
use std::collections::BTreeMap;

struct ByteFixtureSource {
    plugin: &'static DatasetSourcePlugin,
    assets: BTreeMap<&'static str, &'static [u8]>,
}

impl DatasetReadSource for ByteFixtureSource {
    fn plugin(&self) -> &'static DatasetSourcePlugin {
        self.plugin
    }
}

impl DatasetReadPort for ByteFixtureSource {
    fn stat(&self, asset: &str) -> Result<DatasetAssetStat, DatasetReadError> {
        self.assets
            .get(asset)
            .map(|bytes| DatasetAssetStat {
                byte_len: bytes.len() as u64,
                revision: None,
            })
            .ok_or_else(|| DatasetReadError::NotFound(asset.to_owned()))
    }

    fn read_range(
        &self,
        asset: &str,
        range: Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, DatasetReadError> {
        checked_range(range.clone(), max_bytes)?;
        let bytes = self
            .assets
            .get(asset)
            .ok_or_else(|| DatasetReadError::NotFound(asset.to_owned()))?;
        slice_asset(bytes.to_vec(), range)
    }

    fn list(
        &self,
        prefix: &str,
        max_entries: usize,
    ) -> Result<Vec<DatasetAssetEntry>, DatasetReadError> {
        let entries: Vec<_> = self
            .assets
            .iter()
            .filter(|(path, _)| path.starts_with(prefix))
            .map(|(path, bytes)| DatasetAssetEntry {
                path: (*path).to_owned(),
                byte_len: bytes.len() as u64,
            })
            .collect();
        if entries.len() > max_entries {
            return Err(DatasetReadError::TooLarge {
                requested: entries.len() as u64,
                limit: max_entries as u64,
            });
        }
        Ok(entries)
    }
}

fn fixture(plugin: &'static DatasetSourcePlugin) -> ByteFixtureSource {
    ByteFixtureSource {
            plugin,
            assets: BTreeMap::from([
                (
                    "zarr.json",
                    &br#"{"zarr_format":3,"node_type":"group","attributes":{"multiscales":[{"axes":[{"name":"z"},{"name":"y"},{"name":"x"}],"datasets":[{"path":"0"}]}]}}"#[..],
                ),
                (
                    "0/zarr.json",
                    &br#"{"zarr_format":3,"node_type":"array","shape":[4,5,6],"data_type":"uint16","chunk_grid":{"configuration":{"chunk_shape":[2,3,4]}}}"#[..],
                ),
            ]),
        }
}

#[test]
fn local_http_and_s3_byte_fixtures_share_exact_ngff_interpretation() {
    let sources = [
        fixture(&LOCAL_SOURCE_PLUGIN),
        fixture(&HTTPS_SOURCE_PLUGIN),
        fixture(&S3_SOURCE_PLUGIN),
    ];
    let parsed: Vec<_> = sources
        .iter()
        .map(|source| {
            (
                source.plugin().id,
                read_source_dataset_metadata(source).unwrap(),
                read_source_array_info(source, "0").unwrap(),
            )
        })
        .collect();
    for (_, metadata, array) in &parsed {
        assert_eq!(metadata.multiscales[0].datasets[0].path, "0");
        assert_eq!(array.shape, [4, 5, 6]);
        assert_eq!(array.chunks, [2, 3, 4]);
        assert_eq!(array.dtype, "uint16");
    }
    assert_eq!(parsed[0].1, parsed[1].1);
    assert_eq!(parsed[1].1, parsed[2].1);
    assert_eq!(parsed[0].2, parsed[1].2);
    assert_eq!(parsed[1].2, parsed[2].2);
}

#[test]
fn every_read_is_bounded_and_missing_assets_are_exact() {
    let source = fixture(&LOCAL_SOURCE_PLUGIN);
    assert!(matches!(
        source.read_bounded("zarr.json", 1),
        Err(DatasetReadError::TooLarge { .. })
    ));
    assert!(matches!(
        source.read_bounded("missing", 1),
        Err(DatasetReadError::NotFound(path)) if path == "missing"
    ));
}
