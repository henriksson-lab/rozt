pub(crate) fn blockflow_metadata_document(
    value: newvolim_protocol::ImageMetadataDocument,
) -> Result<blockflow::image_metadata::ImageMetadataDocument, String> {
    if value.schema_version != newvolim_protocol::IMAGE_METADATA_SCHEMA_VERSION {
        return Err(format!(
            "unsupported image metadata schema version {}",
            value.schema_version
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blockflow_adapter_rejects_unknown_schema_versions() {
        let mut document = newvolim_protocol::ImageMetadataDocument::default();
        document.schema_version += 1;
        assert!(blockflow_metadata_document(document).is_err());
    }
}
