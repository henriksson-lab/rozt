//! Metadata document and OME image-group translation.

use std::path::{Path, PathBuf};

use super::super::metadata_values::protocol_metadata_property;

pub(crate) fn protocol_metadata_document(
    value: blockflow::image_metadata::ImageMetadataDocument,
) -> newvolim_protocol::ImageMetadataDocument {
    newvolim_protocol::ImageMetadataDocument {
        schema_version: value.schema_version,
        properties: value
            .properties
            .into_iter()
            .map(|(key, value)| (key, protocol_metadata_property(value)))
            .collect(),
        provenance: value
            .provenance
            .map(|value| newvolim_protocol::ImageMetadataProvenance {
                writer: value.writer,
                updated_at_ms: value.updated_at_ms,
            }),
    }
}

pub(crate) fn resolved_image_group(root: &Path) -> Result<PathBuf, String> {
    blockflow::ome_zarr::resolve_ome_image_group(root).map_err(|error| error.to_string())
}
