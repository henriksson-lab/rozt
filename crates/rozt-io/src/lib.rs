//! OME-NGFF metadata and coordinate-transform primitives.
//!
//! Transform composition is deliberately independent of stores and rendering. A level's array
//! coordinates can therefore be mapped into a named physical coordinate system before a camera,
//! picker, or renderer sees them.

mod metadata;
pub use metadata::{
    ArrayInfo, Axis, CoordinateSystem, CoordinateSystemRef, CoordinateTransformation,
    DatasetMetadata, DimensionTransformation, Multiscale, MultiscaleDataset, OmeroChannel,
    OmeroMetadata, OmeroWindow, SceneMetadata, SceneTransformation,
};

mod asset;
pub use asset::{
    DatasetAssetEntry, DatasetAssetStat, DatasetMutationError, DatasetMutationPort,
    DatasetReadError, DatasetReadPort, DatasetSourceProviderId, MAX_REMOTE_ASSET_BYTES,
    MAX_ROOT_METADATA_BYTES,
};

pub use spatial_mesh_asset::{
    decode_single_mesh_glb, encode_single_mesh_glb, DecodedIndexedMesh, GlbMeshError,
};

mod source;
pub use source::{
    fetch_remote_bytes, fetch_remote_metadata, read_remote_dataset_metadata,
    read_source_array_info, read_source_dataset_metadata, DatasetAssetError, DatasetMutationSource,
    DatasetReadSource, DatasetSource, DatasetSourceCapabilities, DatasetSourceError,
    DatasetSourceKind, DatasetSourceOpenAdapter, DatasetSourceOpenRequest, DatasetSourcePlugin,
    DatasetSourceProviderRegistry, LocalSourcePolicy, LocalZarrStore, RemoteFetchError,
    RemoteMetadataError, RemoteSourcePolicy, RemoteSourcePolicyError, RemoteStoreError,
    RemoteZarrStore, S3SourcePolicy, S3SourcePolicyError, S3StoreError, S3ZarrStore,
    SourcePolicyError, SourceProviderRegistryError, SourceProviderVersion, SourceRegistry,
    SourceRegistryError, HTTPS_SOURCE_PLUGIN, LOCAL_SOURCE_PLUGIN, S3_SOURCE_PLUGIN,
};

mod array;
pub use array::{
    read_array_info, read_array_region, read_dataset_metadata, read_local_asset,
    read_v3_raw_u16_volume, LocalArrayReader, LocalAssetError, MetadataError, RawV3U16Volume,
    RawV3U16VolumeError,
};

mod affine_transform;
pub use affine_transform::AffineTransform;

mod transform_graph;
pub use transform_graph::{level_transform, TransformEdge, TransformGraph};

mod timeline;
pub use timeline::{
    read_local_exact_timeline, select_timeline_index, time_coordinate_path, ExactTimeline,
    TimeSelectionPolicy, TimelineError,
};

mod pyramid;
pub use pyramid::{
    propose_pyramid, write_v3_raw_u16_pyramid, write_v3_raw_u16_pyramid_with_origin, PyramidError,
    PyramidLevel, PyramidWriteError,
};

mod transform_error;
pub use transform_error::TransformError;

#[cfg(test)]
mod tests;
