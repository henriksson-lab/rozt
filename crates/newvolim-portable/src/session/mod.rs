//! Desktop-owned local-data session boundary.
//!
//! The webview can ask the host to inspect a user-selected local OME-Zarr root, but it never
//! receives a filesystem handle or arbitrary server-side path access. Pixel transport is a later
//! concern; this module establishes the small, serializable state that transport will consume.

mod annotations;
mod cache;
mod chunks;
mod model;
mod mesh_resources;
mod open;
mod orchestration;

pub use chunks::{DatasetLevelContent, DatasetPixels};
pub use model::{
    DepthScale, InstanceAnnotationPrimitives, LocalSession, NativeDisplacement,
    PalaceNativeScalarChannel,
    PalacePhysicalRay, SessionError, SessionSummary, PORTABLE_DEVICE_ACQUISITIONS,
};
pub use open::{LocalChunkKeyEncoding, LocalOmeZarrSource};

#[cfg(feature = "gpu-runtime")]
mod renderer_context;
#[cfg(not(feature = "gpu-runtime"))]
mod renderer_context_disabled;
#[cfg(feature = "gpu-runtime")]
pub use renderer_context::PortableRendererContext;
#[cfg(not(feature = "gpu-runtime"))]
pub use renderer_context_disabled::PortableRendererContext;

pub(crate) use chunks::{portable_dtype_width, portable_scalar_type};
pub use chunks::{
    chunk_occupancy, ChunkTransportBudget, LoadedLocalChunk, LocalChunkAddress, LocalLayerChunkPlan,
    LocalLayerRenderRequest, NativeChunkScalar, SpatialChunkRegion,
};

#[cfg(test)]
use open::{color_from_channel_name, default_channel_color};

pub use newvolim_protocol::{ChannelSummary, LayerChannelSummary};

#[cfg(test)]
pub(crate) fn write_placement_test_store(
    root: &std::path::Path,
    channels: usize,
    levels: usize,
    spacing: [f64; 3],
) {
    write_placement_test_store_with_translation(root, channels, levels, spacing, [0.; 3]);
}

#[cfg(test)]
pub(crate) fn write_placement_test_store_with_translation(
    root: &std::path::Path,
    channels: usize,
    levels: usize,
    spacing: [f64; 3],
    translation: [f64; 3],
) {
    use serde_json::json;
    use std::fs;
    fs::create_dir_all(root).unwrap();
    let datasets=(0..levels).map(|l|json!({"path":l.to_string(),"coordinateTransformations":[{"type":"scale","scale":[1.,spacing[2],spacing[1]*(1<<l) as f64,spacing[0]*(1<<l) as f64]},{"type":"translation","translation":[0.,translation[2],translation[1],translation[0]]}]})).collect::<Vec<_>>();
    let metadata = json!({"zarr_format":3,"node_type":"group","attributes":{
        "multiscales":[{"version":"0.4","axes":[{"name":"c","type":"channel"},{"name":"z","type":"space","unit":"micrometer"},{"name":"y","type":"space","unit":"micrometer"},{"name":"x","type":"space","unit":"micrometer"}],"datasets":datasets}],
        "omero":{"channels":(0..channels).map(|_|json!({"active":true,"window":{"start":0,"end":4000,"min":0,"max":65535}})).collect::<Vec<_>>()}
    }});
    fs::write(
        root.join("zarr.json"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    for level in 0..levels {
        let side = 8 >> level;
        let array = root.join(level.to_string());
        fs::create_dir_all(&array).unwrap();
        let md = json!({"zarr_format":3,"node_type":"array","shape":[channels,4,side,side],"data_type":"uint16","chunk_grid":{"name":"regular","configuration":{"chunk_shape":[1,4,side,side]}},"chunk_key_encoding":{"name":"default","configuration":{"separator":"/"}},"fill_value":0,"codecs":[{"name":"bytes","configuration":{"endian":"little"}}],"attributes":{}});
        fs::write(array.join("zarr.json"), serde_json::to_vec(&md).unwrap()).unwrap();
        for channel in 0..channels {
            let directory = array.join(format!("c/{channel}/0/0"));
            fs::create_dir_all(&directory).unwrap();
            let mut values = Vec::new();
            for _z in 0..4 {
                for y in 0..side {
                    for x in 0..side {
                        let v = 1000 + 200 * if channel == 0 { x } else { y };
                        values.extend_from_slice(&(v as u16).to_le_bytes());
                    }
                }
            }
            fs::write(directory.join("0"), values).unwrap();
        }
    }
}

#[cfg(test)]
mod tests;
