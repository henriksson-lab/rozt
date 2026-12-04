use crate::DatasetMetadata;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct ZarrV3Root {
    #[serde(default)]
    pub(super) attributes: ZarrV3RootAttributes,
}

#[derive(Default, Deserialize)]
pub(super) struct ZarrV3RootAttributes {
    #[serde(default)]
    ome: Option<DatasetMetadata>,
    #[serde(flatten)]
    legacy: DatasetMetadata,
}

impl ZarrV3RootAttributes {
    pub(super) fn into_dataset_metadata(self) -> DatasetMetadata {
        match self.ome {
            Some(ome)
                if !ome.multiscales.is_empty()
                    || ome.scene.is_some()
                    || ome.version.as_deref() == Some("0.6") =>
            {
                ome
            }
            _ => self.legacy,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ZarrV3Array {
    pub(super) shape: Vec<u64>,
    pub(super) data_type: String,
    pub(super) chunk_grid: ZarrV3ChunkGrid,
    #[serde(default)]
    pub(super) codecs: Vec<ZarrV3CodecDeclaration>,
}

/// A codec entry of array metadata, with its configuration kept as JSON.
#[derive(Deserialize)]
pub(super) struct ZarrV3CodecDeclaration {
    pub(super) name: String,
    #[serde(default)]
    pub(super) configuration: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3RawArray {
    pub(super) shape: Vec<u64>,
    pub(super) data_type: String,
    pub(super) chunk_grid: ZarrV3RawChunkGrid,
    pub(super) chunk_key_encoding: Option<ZarrV3ChunkKeyEncoding>,
    pub(super) codecs: Vec<ZarrV3Codec>,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3RawChunkGrid {
    pub(super) name: String,
    pub(super) configuration: ZarrV3ChunkGridConfiguration,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3ChunkKeyEncoding {
    pub(super) name: String,
    pub(super) configuration: ZarrV3ChunkKeyEncodingConfiguration,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3ChunkKeyEncodingConfiguration {
    pub(super) separator: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3Codec {
    pub(super) name: String,
    pub(super) configuration: ZarrV3CodecConfiguration,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3CodecConfiguration {
    pub(super) endian: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3ChunkGrid {
    pub(super) configuration: ZarrV3ChunkGridConfiguration,
}

#[derive(Deserialize)]
pub(super) struct ZarrV3ChunkGridConfiguration {
    pub(super) chunk_shape: Vec<u64>,
}
