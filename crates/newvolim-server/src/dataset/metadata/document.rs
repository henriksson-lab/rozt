//! Metadata document and OME image-group translation.

use std::path::{Path, PathBuf};

pub(crate) fn resolved_image_group(root: &Path) -> Result<PathBuf, String> {
    blockflow::ome_zarr::resolve_ome_image_group(root).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::metadata_values::blockflow_metadata_document;
    use std::collections::BTreeMap;

    #[test]
    fn blockflow_adapter_round_trips_without_json_translation() {
        let document = newvolim_protocol::ImageMetadataDocument {
            schema_version: newvolim_protocol::IMAGE_METADATA_SCHEMA_VERSION,
            properties: BTreeMap::from([
                (
                    "condition".into(),
                    newvolim_protocol::ImageMetadataProperty::Categorical {
                        value: "treated".into(),
                        display_name: Some("Condition".into()),
                        unit: None,
                        description: Some("experimental condition".into()),
                    },
                ),
                (
                    "exposure".into(),
                    newvolim_protocol::ImageMetadataProperty::Float {
                        value: 4.5,
                        display_name: None,
                        unit: Some("ms".into()),
                        description: None,
                    },
                ),
            ]),
            provenance: Some(newvolim_protocol::ImageMetadataProvenance {
                writer: "test".into(),
                updated_at_ms: 7,
            }),
        };
        let blockflow = blockflow_metadata_document(document.clone()).unwrap();
        assert_eq!(blockflow, document);
    }
}
