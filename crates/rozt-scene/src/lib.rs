//! The GPU- and IO-independent scene and annotation vocabulary shared by ROZT components.
//!
//! Coordinates are always ordered `[x, y, z]` in physical space.  In particular, `z` is not
//! assumed to have the same scale as `x` and `y`.

mod rigid_placement;
pub use rigid_placement::RigidPlacement;

mod mesh_asset;
pub use mesh_asset::MeshAsset;

/// Backend-neutral vector annotations shared by authoring tools and interchange adapters.
pub mod authoring;
pub mod graph_annotation;

mod identity;
pub use identity::AnnotationId;
pub use identity::LayerId;
pub use identity::PhysicalVec3;

mod render_annotation_geometry;
pub use render_annotation_geometry::AnnotationGeometry;

mod render_annotation_geometry_operations;

mod geometry_math;

mod render_annotation;
pub use render_annotation::Annotation;

mod transform;
pub use transform::LayerTransform;

mod channel_window;
pub use channel_window::ChannelWindow;

mod channel_volume_mode;
pub use channel_volume_mode::ChannelVolumeMode;

mod channel_state;
pub use channel_state::ChannelState;

mod label_palette_entry;
pub use label_palette_entry::LabelPaletteEntry;

mod label_palette;
pub use label_palette::LabelPalette;

mod layer_kind;
pub use layer_kind::LayerKind;

mod layer;
pub use layer::Layer;

mod scene;
pub use scene::{Scene, ValidatedAnnotations};

mod error;
pub use error::SceneError;

#[cfg(test)]
mod tests;

mod mesh_display;
pub use mesh_display::{mesh_layer_state, apply_mesh_layer_state};
