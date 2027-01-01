//! Dataset opening and immutable local source descriptions.

mod policy;
mod source;

#[cfg(test)]
pub(in crate::session) use policy::{color_from_channel_name, default_channel_color};
pub(in crate::session) use policy::{
    image_layer_for_dataset, layer_timeline, local_source_identity,
    portable_axis_aligned_transform, scene_time_in_layer_units, scene_unit_conversion,
};
pub(in crate::session) use source::VIRTUAL_SPATIAL_AXIS;
pub use source::{LocalChunkKeyEncoding, LocalOmeZarrSource};
